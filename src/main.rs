#![windows_subsystem = "windows"]

mod alarm;
mod background;
mod config;
mod desktop;
mod icon;
mod labels;
mod manager;
mod monitor;
mod notes;
mod plugin;
mod reset;
mod tasks;
mod tray;

use chrono::{DateTime, Local, TimeZone, Utc};
use config::{Config, Preferences, Status, Task};
use desktop::{Bar, ClickAway, PanelAnchor};
use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    env, fs, io,
    path::PathBuf,
    ptr::null_mut,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND},
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::{GetForegroundWindow, MB_ICONERROR, MessageBoxW},
};

slint::include_modules!();

type TaskKey = (String, String);
type TaskResult = (TaskKey, Task, tasks::ResultView);
const SETTINGS_HEIGHT: i32 = 412;

enum TaskState {
    Running { current_period: bool },
    Finished(tasks::ResultView),
}

struct App {
    sidebar: Sidebar,
    panel: Panel,
    directory: PathBuf,
    config: Config,
    prefs: Preferences,
    background_load: Option<background::Pending>,
    results: HashMap<TaskKey, (Task, TaskState)>,
    task_events: (Sender<TaskResult>, Receiver<TaskResult>),
    plugins: HashMap<TaskKey, plugin::Run>,
    monitors: monitor::Monitors,
    effects: alarm::Effects,
    clock: Instant,
    checked_reset_minute: Option<i64>,
    selected: Option<String>,
    shown_result: Option<TaskKey>,
    panel_anchor: PanelAnchor,
    panel_open: bool,
    panel_handle: HWND,
    click_away: Option<ClickAway>,
    bar: Option<Bar>,
    workspace: manager::Workspace,
    note: Option<notes::Editor>,
    tray: Option<tray::Tray>,
}

impl App {
    fn dismiss_outside_click(&mut self) {
        self.check_label_menu();
        let dismissed = self
            .click_away
            .as_ref()
            .is_some_and(ClickAway::take_dismissal);
        if dismissed && !self.workspace.panel_pinned() {
            self.close_panel();
        }
    }

    fn tick(&mut self) {
        self.poll_background();
        self.poll_note();
        self.dismiss_outside_click();
        self.check_scheduled_resets();
        let finished: Vec<_> = self.task_events.1.try_iter().take(64).collect();
        for (key, task, outcome) in finished {
            self.finish_task(key, task, outcome);
        }
        self.tick_plugins();
        let panel_height = if self.panel.get_settings() {
            SETTINGS_HEIGHT
        } else if self.panel.get_note() || self.workspace.editing {
            515
        } else {
            let description_height = if self.panel.get_description().is_empty() {
                0
            } else {
                32
            };
            let output_height = if self.panel.get_output().is_empty() {
                0
            } else {
                128
            };
            146 + description_height
                + output_height
                + 51 * self.panel.get_tasks().row_count().clamp(1, 5) as i32
                + self
                    .panel
                    .get_tasks()
                    .iter()
                    .map(|task| {
                        i32::from(task.buttons.row_count() > 0) * 42
                            + task.control_rows * 36
                            + i32::from(!task.monitor_message.is_empty()) * 24
                            + i32::from(task.control_columns > 3) * 13
                            + [&task.alarm_result, &task.control_result]
                                .into_iter()
                                .map(|result| {
                                    i32::from(result.has_image) * 190
                                        + i32::from(!result.feedback.is_empty()) * 24
                                })
                                .sum::<i32>()
                    })
                    .sum::<i32>()
                    .min(300)
        };
        if self.bar.is_none() {
            self.bar = desktop::hwnd(self.sidebar.window()).map(Bar::new);
        }
        self.drag_panel();
        let Some(bar) = &mut self.bar else { return };
        if self.panel_open
            && self.panel_handle.is_null()
            && let Some(handle) = desktop::hwnd(self.panel.window())
        {
            self.panel_handle = handle;
            desktop::tool_window(handle, bar.handle());
            if self.workspace.panel_pinned() {
                desktop::detach_window(handle);
            }
            self.click_away = Some(ClickAway::watch(bar.handle(), handle));
        }
        let panel = (self.panel_open && !self.panel_handle.is_null()).then_some(self.panel_handle);
        let auto_hide = self.prefs.auto_hide;
        let keep_open = self.workspace.keep_sidebar()
            || (self.sidebar.get_search_active()
                && unsafe { GetForegroundWindow() } == bar.handle());
        let hidden = match bar.update(auto_hide, panel, keep_open) {
            Ok(hidden) => hidden,
            Err(err) => {
                self.panel
                    .set_desktop_hint(format!("侧栏定位失败：{err}").into());
                return;
            }
        };
        if let Some(handle) = panel.filter(|_| {
            !self.workspace.panel_detached && (!hidden || self.workspace.panel_pinned())
        }) {
            let _ = bar.position_panel(handle, self.panel_anchor, panel_height);
        }
        self.panel
            .set_desktop_hint(bar.work_area_hint(auto_hide).into());
        if hidden && self.panel_open && !self.workspace.panel_pinned() {
            self.close_panel();
        }
        self.sync_note();
        self.update_tray();
    }

    fn check_scheduled_resets(&mut self) {
        let now = Utc::now();
        if self.checked_reset_minute != Some(now.timestamp().div_euclid(60)) {
            self.reset_labels_at(&now.with_timezone(&Local));
        }
    }

    fn reset_labels_at<Tz: TimeZone>(&mut self, now: &DateTime<Tz>) {
        self.checked_reset_minute = Some(now.timestamp().div_euclid(60));
        let day_changed = self
            .workspace
            .day
            .replace(now.date_naive())
            .is_some_and(|day| day != now.date_naive());
        let (changed, reset) = self.prefs.apply_scheduled_resets(&self.config, now);
        let deadlines_changed = self.prefs.check_deadlines(&self.config, now);
        self.monitors
            .sync(&self.config, &self.prefs, Instant::now());
        if changed || deadlines_changed {
            self.save_preferences();
        }
        if reset.is_empty() {
            if day_changed || deadlines_changed {
                self.refresh();
            }
            return;
        }
        self.results.retain(|(label_id, _), (_, state)| {
            if !reset.contains(label_id) {
                return true;
            }
            match state {
                TaskState::Running { current_period } => {
                    *current_period = false;
                    true
                }
                TaskState::Finished(_) => false,
            }
        });
        self.plugins.retain(|(label_id, _), run| {
            if !reset.contains(label_id) {
                return true;
            }
            run.label_state_current = false;
            run.running()
        });
        if self
            .shown_result
            .as_ref()
            .is_some_and(|(label_id, _)| reset.contains(label_id))
        {
            self.shown_result = None;
        }
        self.refresh();
    }

    fn active_alarms(&self) -> impl Iterator<Item = (&str, config::AlarmOptions, Instant)> {
        let plugin_alarms = self.plugins.iter().filter_map(|((label, _), run)| {
            let alarm = run.alarm.as_ref()?;
            Some((
                label.as_str(),
                run.task.plugin.as_ref()?.alarm,
                alarm.raised_at,
            ))
        });
        plugin_alarms
            .chain(self.monitors.active())
            .filter(|(label, _, _)| {
                !self.prefs.labels.trash.contains(*label)
                    && self
                        .config
                        .label(label)
                        .is_some_and(|label| label.kind == config::LabelKind::Task)
            })
    }

    fn tick_plugins(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        let mut recorded = false;
        let mut status_changes = HashMap::new();
        let mut completion_changes = HashSet::new();
        for ((label_id, _), run) in &mut self.plugins {
            let previous = run.state;
            let was_running = run.running();
            let was_current = run.label_state_current;
            changed |= run.poll();
            let Some(label) = self
                .config
                .label(label_id)
                .filter(|label| label.kind == config::LabelKind::Task)
            else {
                continue;
            };
            if run.label_state_current
                && (!was_current || previous != run.state || was_running && !run.running())
            {
                if self
                    .prefs
                    .record_completion(label, &run.task, run.state == Status::Done)
                {
                    recorded = true;
                    if label.requires(&run.task.id) {
                        completion_changes.insert(label_id);
                    }
                }
                if label.complete_when.is_none() && run.task.update_status {
                    let priority = |state| match state {
                        Status::Failed => 3,
                        Status::Working => 2,
                        Status::Pending => 1,
                        Status::Done => 0,
                    };
                    let status = status_changes.entry(label_id.clone()).or_insert(run.state);
                    if priority(run.state) > priority(*status) {
                        *status = run.state;
                    }
                }
            }
        }
        if recorded || !status_changes.is_empty() {
            for id in completion_changes {
                if let Some(label) = self.config.label(id) {
                    self.prefs.mark_label_complete(label);
                }
            }
            for (id, state) in status_changes {
                self.prefs.statuses.insert(id, state);
            }
            self.save_preferences();
            self.monitors.sync(&self.config, &self.prefs, now);
            changed = true;
        }
        changed |= self.monitors.tick(now);
        let mut flags = (false, false);
        for (_, alarm, raised) in self.active_alarms() {
            flags.0 |= alarm.screen_glow;
            flags.1 |= alarm.sound
                && now.saturating_duration_since(raised)
                    < Duration::from_millis(alarm.sound_duration_ms.into());
        }
        let blink = self.clock.elapsed().as_millis() % 900 < 450;
        self.sidebar.set_blink(blink);
        self.panel.set_blink(blink);
        self.effects.update(flags.0, flags.1);
        if changed {
            self.refresh();
        }
    }

    fn open_settings(&mut self) {
        self.dismiss_outside_click();
        if self.panel_open && self.panel.get_settings() {
            self.close_panel();
            return;
        }
        self.close_note();
        self.workspace.reset_panel();
        self.selected = None;
        self.shown_result = None;
        self.panel.invoke_dismiss_colors();
        self.panel.set_background_open(false);
        self.panel.set_picking_color(false);
        self.panel.set_settings(true);
        self.refresh();
        self.open_panel(PanelAnchor::SidebarBottom);
    }

    fn open_panel(&mut self, anchor: PanelAnchor) {
        self.panel_anchor = anchor;
        if !self.panel_open {
            self.panel_open = self.panel.show().is_ok();
        } else {
            self.sync_panel_owner();
        }
        if self.panel_open {
            self.sidebar.set_settings_open(self.panel.get_settings());
            self.tick();
        }
    }

    fn close_panel(&mut self) {
        if !self.panel_open {
            return;
        }
        self.cancel_anchor_preview();
        self.close_label_menu();
        self.close_note();
        self.workspace.reset_panel();
        self.click_away.take();
        self.panel.invoke_dismiss_colors();
        let _ = self.panel.hide();
        self.panel_open = false;
        // Slint may recreate the native window when it is shown again.
        self.panel_handle = null_mut();
        self.selected = None;
        self.shown_result = None;
        self.refresh();
    }

    fn search_edited(&mut self) {
        self.cancel_label_drag();
        self.refresh_label_rows();
    }

    fn refresh_label_rows(&self) {
        let today = Local::now().date_naive();
        let flashing = self
            .active_alarms()
            .filter_map(|(id, alarm, _)| alarm.follow_label.then_some(id))
            .collect::<HashSet<_>>();
        let rows = self
            .visible_labels(today)
            .map(|label| {
                let status = self.status(&label.id, label.status);
                LabelRow {
                    id: label.id.as_str().into(),
                    title: label.title.as_str().into(),
                    status: status.name().into(),
                    tone: status.color(),
                    palette: label.color as i32,
                    hidden: self.prefs.labels.hidden(&label.id, today),
                    alarm: flashing.contains(label.id.as_str()),
                }
            })
            .collect::<Vec<_>>();
        self.sidebar
            .set_no_matches(rows.is_empty() && !self.sidebar.get_search_text().trim().is_empty());
        self.sidebar.set_selected(
            rows.iter()
                .position(|row| self.selected.as_deref() == Some(row.id.as_str()))
                .map_or(-1, |index| index as i32),
        );
        self.sidebar
            .set_labels(sync_model(self.sidebar.get_labels(), rows));
    }

    fn refresh(&self) {
        self.refresh_label_rows();
        self.sidebar.set_auto_hide(self.prefs.auto_hide);
        self.sidebar.set_page(self.workspace.page.index());
        self.sidebar.set_show_hidden(self.prefs.labels.show_hidden);
        self.sidebar.set_locked(self.prefs.labels.locked);
        self.sidebar
            .set_pinned(self.workspace.sidebar_pin && self.prefs.auto_hide);
        self.sidebar
            .set_settings_open(self.panel.get_settings() && self.panel_open);
        self.sidebar.set_nav_alarm(
            matches!(
                self.workspace.page,
                labels::Page::Notes | labels::Page::Trash
            ) && self.active_alarms().next().is_some(),
        );
        self.panel.set_auto_hide(self.prefs.auto_hide);
        self.panel.set_pinned(self.workspace.panel_pinned());
        self.panel.set_editing(self.workspace.editing);
        let selected = self
            .selected
            .as_deref()
            .and_then(|id| self.config.label(id));
        let Some(label) = selected else {
            self.panel.set_note(false);
            self.panel.set_read_only(false);
            self.panel.set_tasks(model(Vec::new()));
            self.panel.set_output("".into());
            return;
        };
        self.panel.set_note(label.kind == config::LabelKind::Note);
        self.panel.set_palette(label.color as i32);
        self.panel
            .set_read_only(self.prefs.labels.trash.contains(&label.id));
        let status = self.status(&label.id, label.status);
        self.panel.set_heading(label.title.as_str().into());
        self.panel
            .set_description(label.description.as_str().into());
        self.panel
            .set_status_index(Status::ALL.iter().position(|item| *item == status).unwrap() as i32);
        self.panel
            .set_status_update_running(self.status_update_running(&label.id));
        let current = self.panel.get_tasks();
        let rows = label
            .tasks
            .iter()
            .enumerate()
            .map(|(index, task)| {
                let key = (label.id.clone(), task.id.clone());
                let (alarm, message) = self.monitors.task(&key);
                let mut row = TaskRow {
                    id: task.id.as_str().into(),
                    title: task.title.as_str().into(),
                    alarm,
                    monitor_message: message.into(),
                    ..Default::default()
                };
                if self.workspace.editing {
                    row.program = task
                        .program
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or_default()
                        .into();
                    row.counts = label.requires(&task.id);
                }
                if let Some(run) = self.plugins.get(&key) {
                    let state = if run.label_state_current {
                        run.state
                    } else {
                        Status::Pending
                    };
                    let mut row = TaskRow {
                        state: state.name().into(),
                        tone: state.color(),
                        running: run.running(),
                        plugin: true,
                        has_result: run.error.is_some(),
                        ..row
                    };
                    let previous = current
                        .row_data(index)
                        .filter(|previous| previous.id == row.id);
                    let mut controls = run
                        .controls()
                        .map(|control| ControlRow {
                            id: control.id.as_str().into(),
                            row: i32::from(control.row),
                            column: i32::from(control.column),
                            text: control.text.as_str().into(),
                            hover: control.hover.as_deref().unwrap_or_default().into(),
                            button: control.is_button(),
                        })
                        .collect::<Vec<_>>();
                    controls.sort_unstable_by_key(|control| (control.row, control.column));
                    row.control_rows = controls.last().map_or(0, |control| control.row);
                    row.control_columns = controls
                        .iter()
                        .map(|control| control.column)
                        .max()
                        .unwrap_or(0);
                    row.controls = sync_model(
                        previous
                            .as_ref()
                            .map(|row| row.controls.clone())
                            .unwrap_or_default(),
                        controls,
                    );
                    if let Some((_, action)) = &run.control_action {
                        row.control_result = action.into();
                    }
                    if let Some(alarm) = &run.alarm {
                        row.alarm = true;
                        row.alarm_id = alarm.data.alarm_id.as_str().into();
                        row.buttons = sync_model(
                            previous.map(|row| row.buttons).unwrap_or_default(),
                            alarm
                                .data
                                .buttons
                                .iter()
                                .map(|button| AlarmButtonRow {
                                    id: button.id.as_str().into(),
                                    label: button.label.as_str().into(),
                                })
                                .collect(),
                        );
                        row.alarm_result = (&alarm.action).into();
                    }
                    return row;
                }
                let state = self.results.get(&key).map(|(_, state)| state);
                let (running, has_result, status, tone) = match state {
                    Some(TaskState::Running { .. }) => (true, false, "", Status::Working.color()),
                    Some(TaskState::Finished(result)) if result.ok => {
                        (false, true, "完成", Status::Done.color())
                    }
                    Some(TaskState::Finished(_)) => (false, true, "失败", Status::Failed.color()),
                    None if self.prefs.task_completed(label, task) => {
                        (false, false, "完成", Status::Done.color())
                    }
                    None => (false, false, "", slint::Color::from_rgb_u8(80, 70, 48)),
                };
                if !self.workspace.editing
                    && task.fit_work_area
                    && let Ok(area) = desktop::work_area()
                {
                    let width = area.right - area.left;
                    let height = area.bottom - area.top;
                    row.title = format!("{width} × {height}").into();
                }
                TaskRow {
                    state: status.into(),
                    tone,
                    running,
                    has_result,
                    ..row
                }
            })
            .collect();
        self.panel.set_tasks(sync_model(current, rows));
        let output = self.shown_result.as_ref().and_then(|key| {
            if let Some(run) = self.plugins.get(key) {
                return run.error.as_deref();
            }
            match self.results.get(key) {
                Some((_, TaskState::Finished(result))) => Some(result.text.as_str()),
                _ => None,
            }
        });
        self.panel.set_output(output.unwrap_or_default().into());
    }

    fn status_update_running(&self, label_id: &str) -> bool {
        if self
            .config
            .label(label_id)
            .is_some_and(|label| label.complete_when.is_some())
        {
            return false;
        }
        self.results.iter().any(|((id, _), (task, state))| {
            id == label_id
                && task.update_status
                && matches!(
                    state,
                    TaskState::Running {
                        current_period: true
                    }
                )
        }) || self.plugins.iter().any(|((id, _), run)| {
            id == label_id
                && run.task.update_status
                && run.label_state_current
                && run.running()
                && run.state == Status::Working
        })
    }

    fn status(&self, label_id: &str, initial: Status) -> Status {
        if self.status_update_running(label_id) {
            Status::Working
        } else {
            self.prefs
                .statuses
                .get(label_id)
                .copied()
                .unwrap_or(initial)
        }
    }

    fn write_preferences(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.prefs).map_err(io::Error::other)?;
        config::write_atomic(&self.directory.join("preferences.json"), &bytes)
    }

    fn save_preferences(&self) {
        if let Err(err) = self.write_preferences() {
            self.panel.set_notice(format!("设置保存失败：{err}").into());
        }
    }

    fn task(&self, index: i32) -> Option<(TaskKey, Task)> {
        let id = self.selected.as_ref()?;
        let label = self.config.label(id)?;
        let task = label.tasks.get(index as usize)?.clone();
        Some(((id.clone(), task.id.clone()), task))
    }

    fn run_task(&mut self, index: i32) {
        self.check_scheduled_resets();
        let Some((key, task)) = self.task(index) else {
            return;
        };
        if self.prefs.labels.trash.contains(&key.0) {
            return;
        }
        if matches!(self.results.get(&key), Some((_, TaskState::Running { .. }))) {
            return;
        }
        if self.plugins.get(&key).is_some_and(plugin::Run::running) {
            return;
        }
        if let Some(label) = self.config.label(&key.0)
            && self.prefs.record_completion(label, &task, false)
        {
            self.save_preferences();
        }
        if task.plugin.is_some() {
            self.shown_result = Some(key.clone());
            self.plugins.insert(
                key,
                plugin::Run::start(task, self.config.variables.clone(), self.directory.clone()),
            );
            self.refresh();
            return;
        }
        self.results.insert(
            key.clone(),
            (
                task.clone(),
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        self.shown_result = Some(key.clone());
        if task.fit_work_area {
            self.close_panel();
        } else {
            self.refresh();
        }
        let directory = self.directory.clone();
        let variables = self.config.variables.clone();
        let completed = self.task_events.0.clone();
        std::thread::spawn(move || {
            tasks::execute(&task, variables.as_ref(), &directory, |outcome| {
                let _ = completed.send((key, task.clone(), outcome));
            });
        });
    }

    fn alarm_click(&mut self, task_id: &str, alarm_id: &str, button_id: &str) {
        if let Some(label_id) = &self.selected
            && !self.prefs.labels.trash.contains(label_id)
            && let Some(run) = self
                .plugins
                .get_mut(&(label_id.clone(), task_id.to_owned()))
        {
            run.click(alarm_id, button_id, &self.directory);
            self.refresh();
        }
    }

    fn control_click(&mut self, task_id: &str, control_id: &str) {
        if let Some(label_id) = &self.selected
            && !self.prefs.labels.trash.contains(label_id)
            && let Some(run) = self
                .plugins
                .get_mut(&(label_id.clone(), task_id.to_owned()))
        {
            run.click_control(control_id, &self.directory);
            self.refresh();
        }
    }

    fn dismiss_image(&mut self, task_id: &str, alarm_id: &str) {
        if let Some(label_id) = &self.selected
            && let Some(run) = self
                .plugins
                .get_mut(&(label_id.clone(), task_id.to_owned()))
        {
            let feedback = if alarm_id.is_empty() {
                run.control_action.as_mut().map(|(_, action)| action)
            } else {
                run.alarm
                    .as_mut()
                    .filter(|alarm| alarm.data.alarm_id == alarm_id)
                    .map(|alarm| &mut alarm.action)
            };
            if let Some(feedback) = feedback {
                feedback.image = None;
                self.refresh();
            }
        }
    }

    fn finish_task(&mut self, key: TaskKey, task: Task, outcome: tasks::ResultView) {
        self.check_scheduled_resets();
        let label_id = key.0.clone();
        if let Some(preset) = self.config.matching_task(&label_id, &task) {
            let update_status = preset.update_status;
            let ok = outcome.ok;
            self.results
                .insert(key, (preset.clone(), TaskState::Finished(outcome)));
            let label = self.config.label(&label_id).unwrap();
            let recorded = self.prefs.record_completion(label, &task, ok);
            if label.complete_when.is_some() {
                if recorded && label.requires(&task.id) {
                    self.prefs.mark_label_complete(label);
                }
            } else if update_status {
                let failure = self.results.iter().any(|((id, _), (task, state))| {
                    id == &label_id
                        && task.update_status
                        && matches!(state, TaskState::Finished(result) if !result.ok)
                });
                let status = if failure {
                    Status::Failed
                } else {
                    Status::Done
                };
                self.prefs.statuses.insert(label_id, status);
            }
            if recorded || update_status {
                self.monitors
                    .sync(&self.config, &self.prefs, Instant::now());
                self.save_preferences();
            }
        } else {
            self.results.remove(&key);
        }
        self.refresh();
    }

    // An independent task may already have succeeded when its first deadline is added.
    fn reconcile_monitored_tasks(&mut self) -> bool {
        let mut changed = false;
        self.results.retain(|(id, _), (task, state)| {
            let TaskState::Finished(result) = state else {
                return true;
            };
            let Some(preset) = self.config.matching_task(id, task) else {
                return false;
            };
            if preset.complete_on != task.complete_on {
                return false;
            }
            if result.ok
                && preset.alarm_cron.is_some()
                && let Some(label) = self.config.label(id)
            {
                changed |= self.prefs.record_completion(label, task, true);
            }
            true
        });
        for ((id, _), run) in &self.plugins {
            if run.label_state_current
                && run.state == Status::Done
                && self
                    .config
                    .matching_task(id, &run.task)
                    .is_some_and(|t| t.alarm_cron.is_some())
                && let Some(label) = self.config.label(id)
            {
                changed |= self.prefs.record_completion(label, &run.task, true);
            }
        }
        changed
    }

    fn reload(&mut self) {
        self.cancel_label_drag();
        self.check_scheduled_resets();
        match Config::load(&self.directory.join("labels.json")) {
            Ok(config) => {
                self.results.retain(|(id, _), (task, state)| {
                    let running = matches!(state, TaskState::Running { .. });
                    let preset = config.matching_task(id, task);
                    // A completed run only counts if its outcome was tracked at completion.
                    task.update_status = preset.is_some_and(|preset| preset.update_status)
                        && (running || task.update_status);
                    running || preset.is_some()
                });
                self.plugins.retain(|(id, _), run| {
                    if let Some(preset) = config.matching_task(id, &run.task) {
                        let complete_on = run.task.complete_on;
                        run.task = preset.clone();
                        run.task.complete_on = complete_on;
                        true
                    } else {
                        false
                    }
                });
                let mut prefs_changed = self.prefs.prune_completions(&config);
                for label in &config.labels {
                    if self.prefs.completion_met(label)
                        && !self
                            .config
                            .label(&label.id)
                            .is_some_and(|previous| self.prefs.completion_met(previous))
                    {
                        self.prefs.statuses.insert(label.id.clone(), Status::Done);
                        prefs_changed = true;
                    }
                }
                self.config = config;
                prefs_changed |= self.reconcile_monitored_tasks();
                if prefs_changed {
                    self.save_preferences();
                }
                self.panel.set_notice("配置已读取".into());
                self.checked_reset_minute = None;
                self.check_scheduled_resets();
                self.refresh();
                self.tick_plugins();
            }
            Err(err) => self.panel.set_notice(format!("配置读取失败：{err}").into()),
        }
    }
}

impl From<&plugin::ActionFeedback> for ActionDetails {
    fn from(action: &plugin::ActionFeedback) -> Self {
        Self {
            busy: action.busy(),
            feedback: action.feedback.as_str().into(),
            image: action.image.clone().unwrap_or_default(),
            has_image: action.image.is_some(),
        }
    }
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

fn sync_model<T: Clone + PartialEq + 'static>(current: ModelRc<T>, rows: Vec<T>) -> ModelRc<T> {
    let Some(current_rows) = current.as_any().downcast_ref::<VecModel<T>>() else {
        return model(rows);
    };
    if current_rows.row_count() == rows.len() {
        for (index, row) in rows.into_iter().enumerate() {
            if current_rows.row_data(index).as_ref() != Some(&row) {
                current_rows.set_row_data(index, row);
            }
        }
    } else {
        current_rows.set_vec(rows);
    }
    current
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

fn with_app(action: impl FnOnce(&mut App)) {
    APP.with(|slot| {
        // Native menus and file dialogs can pump messages during a callback.
        if let Ok(mut slot) = slot.try_borrow_mut()
            && let Some(app) = slot.as_mut()
        {
            action(app);
        }
    });
}

fn toggle_mode() {
    with_app(|app| {
        app.prefs.auto_hide = !app.prefs.auto_hide;
        app.workspace.sidebar_pin = false;
        app.save_preferences();
        app.refresh();
        app.tick();
    });
}

struct Lock(HANDLE);
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn main() {
    if let Err(err) = run() {
        unsafe {
            MessageBoxW(
                null_mut(),
                desktop::wide(&err.to_string()).as_ptr(),
                desktop::wide("白狐标签").as_ptr(),
                MB_ICONERROR,
            );
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let lock = unsafe {
        CreateMutexW(
            null_mut(),
            0,
            desktop::wide("Local\\WhiteFox.Note").as_ptr(),
        )
    };
    if lock.is_null() {
        return Err(io::Error::last_os_error().into());
    }
    let already_open = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _lock = Lock(lock);
    if already_open {
        return Ok(());
    }
    let directory = match env::args_os().nth(1) {
        Some(flag) if flag == "--data-dir" => {
            env::current_dir()?.join(env::args_os().nth(2).ok_or("--data-dir 缺少路径")?)
        }
        Some(_) => return Err("参数格式为 --data-dir 路径".into()),
        None => PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("找不到本机应用数据目录")?)
            .join("WhiteFoxNote"),
    };
    fs::create_dir_all(&directory)?;
    let path = directory.join("labels.json");
    if !path.try_exists()? {
        config::write_atomic(&path, config::EXAMPLE.as_bytes())?;
    }
    let (config, mut notice) = match Config::load(&path) {
        Ok(config) => (config, String::new()),
        Err(err) => (Config::default(), format!("配置读取失败：{err}")),
    };
    let prefs = match config::read_json(&directory.join("preferences.json")) {
        Ok(prefs) => prefs,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Preferences::default(),
        Err(err) => {
            notice.push_str(&format!("\n设置读取失败：{err}"));
            Preferences::default()
        }
    };
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        // All top-level surfaces belong to the tray app, including after Explorer restarts.
        .with_winit_window_attributes_hook(|attrs| attrs.with_skip_taskbar(true))
        .select()?;
    let sidebar = Sidebar::new()?;
    let panel = Panel::new()?;
    let logo = icon::window_icon();
    sidebar.set_app_icon(logo.clone());
    panel.set_app_icon(logo);
    panel.set_status_options(model(
        Status::ALL
            .into_iter()
            .map(|status| StatusOption {
                title: status.name().into(),
                tone: status.color(),
            })
            .collect(),
    ));
    panel.set_notice(notice.into());
    sidebar.on_open_label(|id, anchor| with_app(|app| app.open_label(&id, anchor)));
    sidebar.on_request_delete(|id| with_app(|app| app.request_delete(id.as_str())));
    sidebar.on_label_press(|id, x, y, width| with_app(|app| app.label_press(&id, x, y, width)));
    sidebar.on_label_menu(|id, center| with_app(|app| app.label_menu(&id, center)));
    sidebar.on_label_pointer(|id, event| with_app(|app| app.label_pointer(&id, event)));
    sidebar.on_change_page(|page| with_app(|app| app.select_page(page)));
    sidebar.on_toggle_hidden(|| with_app(App::toggle_hidden_labels));
    sidebar.on_toggle_lock(|| with_app(App::toggle_label_lock));
    sidebar.on_toggle_pin(|| with_app(App::toggle_sidebar_pin));
    sidebar.on_add_label(|task| {
        with_app(|app| {
            app.add_label(if task {
                config::LabelKind::Task
            } else {
                config::LabelKind::Note
            })
        })
    });
    sidebar.on_open_settings(|| with_app(App::open_settings));
    sidebar.on_search_edited(|| with_app(App::search_edited));
    sidebar.on_dismiss_panel(|| with_app(App::close_panel));
    sidebar.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::KeepWindowShown
    });
    panel.on_toggle_mode(toggle_mode);
    background::connect(&panel);
    panel.on_dismiss(|| with_app(App::close_panel));
    panel.on_toggle_edit(|| with_app(App::toggle_edit));
    panel.on_note_edit_title(|text| with_app(|app| app.note_edit_title(text.as_str())));
    panel.on_note_action(|action| with_app(|app| app.note_action(action.as_str())));
    panel.on_note_link(|address| with_app(|app| app.note_insert_link(address.as_str())));
    panel.on_change_color(|color| with_app(|app| app.change_label_color(color)));
    panel.on_edit_task(|id| with_app(|app| app.edit_task(id.as_str())));
    panel.on_cancel_task(|| with_app(App::cancel_task_edit));
    panel.on_save_task(|form| with_app(|app| app.save_task_edit(form)));
    panel.on_next_alarm(|text| manager::task_editor::next_alarm(&text));
    panel.on_browse_task(|folder| with_app(|app| app.browse_task_path(folder)));
    panel.on_change_completion(|mode, count| with_app(|app| app.change_completion(mode, count)));
    panel.on_show_plan(|open| with_app(|app| app.show_plan(open)));
    panel.on_edit_cron(|index, text| with_app(|app| app.edit_cron(index, text.as_str())));
    panel.on_remove_cron(|index| with_app(|app| app.remove_cron(index)));
    panel.on_add_cron(|| with_app(App::add_cron));
    panel.on_save_crons(|| with_app(App::save_crons));
    panel.on_toggle_pin(|| with_app(App::toggle_panel_pin));
    panel.on_begin_drag(|| with_app(App::begin_panel_drag));
    panel.window().on_close_requested(|| {
        with_app(App::close_panel);
        slint::CloseRequestResponse::KeepWindowShown
    });
    panel.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    panel.on_choose_status(|index| {
        with_app(|app| {
            app.check_scheduled_resets();
            if let Some(id) = app.selected.clone()
                && !app.prefs.labels.trash.contains(&id)
                && !app.status_update_running(&id)
                && let Some(status) = Status::ALL.get(index as usize)
            {
                app.prefs.statuses.insert(id, *status);
                app.save_preferences();
                app.refresh();
            }
        })
    });
    panel.on_run_task(|index| with_app(|app| app.run_task(index)));
    panel.on_control_click(|task, control| with_app(|app| app.control_click(&task, &control)));
    panel.on_alarm_click(|task, alarm, button| {
        with_app(|app| app.alarm_click(&task, &alarm, &button))
    });
    panel.on_dismiss_image(|task, alarm| with_app(|app| app.dismiss_image(&task, &alarm)));
    panel.on_show_result(|index| {
        with_app(|app| {
            if let Some((key, _)) = app.task(index) {
                app.shown_result = if app.shown_result.as_ref() == Some(&key) {
                    None
                } else {
                    Some(key)
                };
                app.refresh();
            }
        })
    });
    panel.on_edit_config(|| with_app(App::edit_config));
    panel.on_reload_config(|| with_app(App::reload));
    sidebar.show()?;
    let mut app = App {
        sidebar,
        panel,
        directory,
        config,
        prefs,
        background_load: None,
        results: HashMap::new(),
        task_events: mpsc::channel(),
        plugins: HashMap::new(),
        monitors: Default::default(),
        effects: alarm::Effects::default(),
        clock: Instant::now(),
        checked_reset_minute: None,
        selected: None,
        shown_result: None,
        panel_anchor: PanelAnchor::Top,
        panel_open: false,
        panel_handle: null_mut(),
        click_away: None,
        bar: None,
        workspace: manager::Workspace::default(),
        note: None,
        tray: None,
    };
    app.load_background();
    app.check_scheduled_resets();
    app.refresh();
    APP.set(Some(app));
    let timer = Timer::default();
    timer.start(TimerMode::Repeated, Duration::from_millis(40), || {
        with_app(App::tick)
    });
    let result = slint::run_event_loop_until_quit();
    timer.stop();
    // Release the AppBar while its HWND still exists.
    with_app(|app| {
        app.close_label_menu();
        app.close_note();
        app.tray.take();
        app.bar.take();
    });
    APP.set(None);
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{
        Platform, PlatformError, WindowAdapter, set_platform,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
    };
    use std::rc::Rc;

    pub(crate) struct TestPlatform;

    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    pub(crate) fn test_app(directory: &std::path::Path, settings: serde_json::Value) -> App {
        set_platform(Box::new(TestPlatform)).unwrap();
        App {
            sidebar: Sidebar::new().unwrap(),
            panel: Panel::new().unwrap(),
            directory: directory.into(),
            config: serde_json::from_value(settings).unwrap(),
            prefs: Preferences::default(),
            background_load: None,
            results: HashMap::new(),
            task_events: mpsc::channel(),
            plugins: HashMap::new(),
            monitors: Default::default(),
            effects: alarm::Effects::default(),
            clock: Instant::now(),
            checked_reset_minute: None,
            selected: Some("label".into()),
            shown_result: None,
            panel_anchor: PanelAnchor::Top,
            panel_open: false,
            panel_handle: null_mut(),
            click_away: None,
            bar: None,
            workspace: manager::Workspace::default(),
            note: None,
            tray: None,
        }
    }

    pub(crate) fn click(window: &slint::Window, x: f32, y: f32) {
        use slint::{
            LogicalPosition,
            platform::{PointerEventButton, WindowEvent},
        };
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    #[test]
    fn creation_menu_and_header_palette_respond_to_pointer_input() {
        use slint::PhysicalSize;
        use std::cell::Cell;
        let directory = tempfile::tempdir().unwrap();
        let app = test_app(directory.path(), serde_json::json!({"labels":[]}));
        let added = Rc::new(Cell::new(None));
        let color = Rc::new(Cell::new(None));
        app.sidebar.on_add_label({
            let added = added.clone();
            move |task| added.set(Some(task))
        });
        app.panel.on_change_color({
            let color = color.clone();
            move |index| color.set(Some(index))
        });
        app.sidebar.show().unwrap();
        let bar = app.sidebar.window();
        bar.set_size(PhysicalSize::new(216, 600));
        let open = || {
            click(bar, 186., 28.);
            assert_eq!(
                added.take(),
                None,
                "opening the menu must not create a label"
            );
        };
        open();
        click(bar, 132., 72.);
        assert_eq!(added.take(), Some(false));
        open();
        click(bar, 132., 108.);
        assert_eq!(added.take(), Some(true));
        open();
        click(bar, 25., 180.);
        click(bar, 132., 72.);
        assert_eq!(added.take(), None, "clicking away must dismiss the menu");
        open();
        bar.dispatch_event(slint::platform::WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
        click(bar, 132., 108.);
        assert_eq!(added.take(), None, "Escape must dismiss the menu");

        app.panel.set_note(true);
        app.panel.show().unwrap();
        let panel = app.panel.window();
        panel.set_size(PhysicalSize::new(368, 515));
        for (is_note, editing) in [(true, false), (true, true), (false, true)] {
            app.panel.set_note(is_note);
            app.panel.set_editing(editing);
            click(panel, 229., 30.);
            click(panel, 259., 74.);
            assert_eq!(color.take(), Some(4));
        }
        app.panel.set_read_only(true);
        click(panel, 229., 30.);
        click(panel, 259., 74.);
        assert_eq!(color.take(), None);
    }

    #[test]
    fn navigation_tabs_use_the_full_icon_and_label_area() {
        use std::cell::Cell;
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path(), serde_json::json!({"labels":[]}));
        let current = Rc::new(Cell::new(-1));
        let page = current.clone();
        app.sidebar.on_change_page(move |index| page.set(index));
        let page = current.clone();
        app.sidebar.on_open_settings(move || page.set(4));
        app.sidebar.show().unwrap();
        let bar = app.sidebar.window();
        bar.set_size(slint::PhysicalSize::new(216, 515));
        for i in 0..5 {
            for y in [472., 497.] {
                let x = 21.6 + i as f32 * 43.2;
                bar.dispatch_event(slint::platform::WindowEvent::PointerMoved {
                    position: slint::LogicalPosition::new(x, y),
                });
                let snapshot = bar.take_snapshot().unwrap();
                let expected = if i == 0 {
                    (255, 196, 55)
                } else {
                    (255, 240, 189)
                };
                // Verify both ends of the entire tab, well outside its icon and text.
                for edge in [x as usize - 17, x as usize + 17] {
                    for row in [454, 511] {
                        let pixel = snapshot.as_slice()[row * 216 + edge];
                        assert_eq!((pixel.r, pixel.g, pixel.b), expected, "tab {i}, y={y}");
                    }
                }
                click(bar, x, y);
                assert_eq!(current.replace(-1), i, "tab {i} at y={y}");
            }
        }
        app.sidebar.set_page(1);
        app.sidebar.set_nav_alarm(true);
        app.sidebar.set_blink(true);
        let snapshot = bar.take_snapshot().unwrap();
        let footer = &snapshot.as_slice()[450 * 216..];
        for (color, minimum) in [((255, 212, 96), 280), ((255, 219, 221), 500)] {
            assert!(footer.iter().filter(|p| (p.r, p.g, p.b) == color).count() > minimum);
        }
    }

    #[test]
    fn live_search_filters_typing_across_pages_and_clears_without_submit() {
        use slint::platform::{Key, WindowEvent};
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(
            dir.path(),
            serde_json::json!({"labels":[
                {"id":"n","title":"项目周报","type":"note"},
                {"id":"t","title":"周会 ABC"},
                {"id":"h","title":"周会记录","type":"note"},
                {"id":"d","title":"周会旧任务"},
                {"id":"x","title":"购物清单","type":"note"}
            ]}),
        );
        app.prefs
            .labels
            .hidden
            .insert("h".into(), labels::Hidden::Always);
        app.prefs.labels.trash.insert("d".into());
        app.prefs.labels.order = vec!["t".into(), "n".into()];
        app.sidebar
            .on_search_edited(|| with_app(App::search_edited));
        app.sidebar
            .on_change_page(|index| with_app(|app| app.select_page(index)));
        app.refresh();
        app.sidebar.show().unwrap();
        let sidebar = app.sidebar.clone_strong();
        let bar = sidebar.window();
        bar.set_size(slint::PhysicalSize::new(216, 515));
        APP.set(Some(app));
        let ids = || {
            sidebar
                .get_labels()
                .iter()
                .map(|row| row.id.to_string())
                .collect::<Vec<_>>()
        };
        let type_key = |text: slint::SharedString| {
            bar.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            bar.dispatch_event(WindowEvent::KeyReleased { text });
        };
        assert_eq!(ids(), ["t", "n", "x"]);
        click(bar, 64., 72.);
        type_key("周".into());
        assert_eq!(ids(), ["t", "n"]);
        type_key("会".into());
        assert_eq!(ids(), ["t"]);
        type_key("外".into());
        assert!(sidebar.get_no_matches());
        type_key(Key::Backspace.into());
        assert_eq!(ids(), ["t"]);
        click(bar, 151., 481.);
        assert_eq!(ids(), ["d"]);
        click(bar, 22., 481.);
        assert_eq!(ids(), ["t"]);
        click(bar, 183., 72.);
        assert_eq!(ids(), ["t", "n", "x"]);
        type_key("a".into());
        type_key("b".into());
        assert_eq!(ids(), ["t"]);
        type_key(Key::Escape.into());
        assert_eq!(ids(), ["t", "n", "x"]);
        assert!(sidebar.get_search_text().is_empty());
        APP.set(None);
    }

    #[test]
    fn trash_button_requests_confirmation_without_opening_the_note() {
        use std::cell::RefCell;
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(
            dir.path(),
            serde_json::json!({
                "labels":[{"id":"label","title":"笔记","type":"note"}]
            }),
        );
        let action = Rc::new(RefCell::new(String::new()));
        let opened = action.clone();
        app.sidebar
            .on_open_label(move |id, _| *opened.borrow_mut() = format!("open {id}"));
        let requested = action.clone();
        app.sidebar
            .on_request_delete(move |id| *requested.borrow_mut() = format!("confirm {id}"));
        app.refresh();
        app.sidebar.show().unwrap();
        let bar = app.sidebar.window();
        bar.set_size(slint::PhysicalSize::new(216, 515));
        click(bar, 163., app.sidebar.get_list_y() + 24.);
        assert_eq!(action.take(), "open label");
        app.prefs.labels.trash.insert("label".into());
        app.workspace.page = labels::Page::Trash;
        app.refresh();
        click(bar, 163., app.sidebar.get_list_y() + 24.);
        assert_eq!(action.take(), "confirm label");
        assert!(app.prefs.labels.trash.contains("label"));
        click(bar, 53., app.sidebar.get_list_y() + 24.);
        assert_eq!(action.take(), "open label");
    }

    #[test]
    fn permanent_deletion_is_scoped_to_the_confirmed_trashed_note() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("labels.json");
        let settings = json!({"labels":[
            {"id":"label","title":"待删除","type":"note"},
            {"id":"other","title":"保留","type":"note"}
        ]});
        let mut app = test_app(dir.path(), settings.clone());
        let note = notes::note_directory(dir.path(), "label");
        let other = notes::note_directory(dir.path(), "other");
        for folder in [&note, &other] {
            fs::create_dir_all(folder.join("files")).unwrap();
            fs::create_dir_all(folder.join("images")).unwrap();
            fs::write(folder.join("document.json"), "{}").unwrap();
            fs::write(folder.join("files/copy.txt"), "copy").unwrap();
            fs::write(folder.join("images/photo"), "image").unwrap();
        }
        fs::write(&path, settings.to_string()).unwrap();
        assert!(app.delete_trashed_label("label").is_err());
        app.workspace.page = labels::Page::Trash;
        assert!(app.delete_trashed_label("label").is_err());
        app.prefs.labels.trash.insert("label".into());
        app.prefs.labels.order = vec!["other".into(), "label".into()];
        app.prefs
            .labels
            .hidden
            .insert("label".into(), labels::Hidden::Always);
        app.prefs.statuses.insert("label".into(), Status::Done);
        app.prefs.statuses.insert("other".into(), Status::Working);
        let mut changed = settings.clone();
        changed["labels"][0]["title"] = json!("其他程序修改过的标签");
        fs::write(&path, changed.to_string()).unwrap();
        assert!(app.delete_trashed_label("label").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), changed.to_string());
        assert!(note.join("document.json").exists());
        assert!(app.prefs.labels.trash.contains("label"));
        fs::write(&path, settings.to_string()).unwrap();
        app.panel.show().unwrap();
        app.panel_open = true;
        app.delete_trashed_label("label").unwrap();
        assert!(!app.panel_open && app.selected.is_none());
        assert!(!note.exists());
        assert!(other.join("files/copy.txt").exists() && other.join("images/photo").exists());
        let config = Config::load(&path).unwrap();
        assert!(config.label("label").is_none() && config.label("other").is_some());
        let saved: Preferences = config::read_json(&dir.path().join("preferences.json")).unwrap();
        assert!(saved.labels.trash.is_empty() && saved.labels.hidden.is_empty());
        assert_eq!(saved.labels.order, ["other"]);
        assert!(
            !saved.statuses.contains_key("label") && saved.statuses["other"] == Status::Working
        );
    }

    #[test]
    fn deleting_task_label_keeps_external_files_and_discards_late_results() {
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("script.cmd");
        fs::write(&script, "external file").unwrap();
        let path = dir.path().join("labels.json");
        let settings = json!({"labels":[{"id":"label","title":"任务","complete_when":{"mode":"all"},
            "tasks":[{"id":"t","program":script,"title":"测试","update_status":true}]}]});
        fs::write(&path, settings.to_string()).unwrap();
        let mut app = test_app(dir.path(), settings);
        app.workspace.page = labels::Page::Trash;
        app.prefs.labels.trash.insert("label".into());
        let label = app.config.label("label").unwrap();
        let task = label.tasks[0].clone();
        assert!(app.prefs.record_completion(label, &task, true));
        app.prefs.apply_scheduled_resets(&app.config, &Local::now());
        let key = ("label".to_owned(), "t".to_owned());
        app.results.insert(
            key.clone(),
            (
                task.clone(),
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        app.delete_trashed_label("label").unwrap();
        assert!(app.results.is_empty());
        app.finish_task(
            key,
            task,
            tasks::ResultView {
                ok: true,
                text: "late".into(),
            },
        );
        assert!(app.results.is_empty() && app.prefs.statuses.is_empty());
        assert!(Config::load(&path).unwrap().labels.is_empty());
        assert_eq!(fs::read_to_string(script).unwrap(), "external file");
        let prefs: serde_json::Value =
            config::read_json(&dir.path().join("preferences.json")).unwrap();
        assert!(prefs.get("reset_periods").is_none() && prefs.get("task_completions").is_none());
    }

    #[test]
    fn task_overview_opens_the_form_and_keeps_actions_visible() {
        use std::cell::{Cell, RefCell};
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app(
            dir.path(),
            serde_json::json!({"labels":[{
                "id":"label","title":"每日工作","complete_when":{"mode":"at_least","count":3},
                "tasks":[
                  {"id":"report","title":"生成日报","program":"D:\\Apps\\python.exe","args":["report.py","--yesterday"],"cwd":"D:\\Scripts\\Daily","update_status":true},
                  {"id":"sync","title":"同步工作目录","program":"pwsh.exe"},
                  {"id":"open","title":"打开工作台","program":"msedge.exe"},
                  {"id":"logs","title":"归档日志","program":"7z.exe"}
                ]
            }]}),
        );
        app.toggle_edit();
        let panel = app.panel.clone_strong();
        panel.show().unwrap();
        let window = panel.window();
        window.set_size(slint::PhysicalSize::new(368, 515));
        let edited = Rc::new(RefCell::new(None));
        let target = edited.clone();
        panel.on_edit_task(move |id| *target.borrow_mut() = Some(id));
        let action = Rc::new(Cell::new(""));
        let target = action.clone();
        panel.on_cancel_task(move || target.set("cancel"));
        let target = action.clone();
        panel.on_save_task(move |_| target.set("save"));
        let target = action.clone();
        panel.on_browse_task(move |folder| target.set(if folder { "folder" } else { "program" }));
        let target = action.clone();
        panel.on_show_plan(move |open| target.set(if open { "plan" } else { "discard" }));
        let rule = Rc::new(Cell::new(None));
        let target = rule.clone();
        panel.on_change_completion(move |mode, count| target.set(Some((mode, count))));
        assert_eq!(panel.get_tasks().row_data(0).unwrap().program, "python.exe");
        assert_eq!(panel.get_schedule_summary(), "每天 00:00");
        click(window, 225., 164.);
        assert_eq!(rule.take(), Some((3, 2)));
        click(window, 290., 164.);
        assert_eq!(rule.take(), Some((3, 4)));
        click(window, 218., 124.);
        assert_eq!(rule.take(), Some((2, 1)));
        click(window, 302., 216.);
        assert_eq!(edited.take().unwrap(), "");
        click(window, 94., 258.);
        assert_eq!(edited.take().unwrap(), "report");
        click(window, 130., 451.);
        assert_eq!(action.take(), "plan");
        app.show_plan(true);
        click(window, 66., 115.);
        assert_eq!(action.take(), "discard");
        app.show_plan(false);
        app.edit_task("report");
        assert!(!panel.get_creating_task());
        click(window, 87., 393.);
        assert!(panel.get_task_form().complete_on_start);
        click(window, 329., 434.);
        assert!(!panel.get_task_form().update_status);
        click(window, 333., 169.);
        assert_eq!(action.take(), "program");
        click(window, 333., 328.);
        assert_eq!(action.take(), "folder");
        click(window, 27., 27.);
        assert_eq!(action.take(), "cancel");
        panel.set_completion_mode(2);
        click(window, 329., 435.);
        assert!(!panel.get_task_form().counts);
        for height in [515, 320] {
            window.set_size(slint::PhysicalSize::new(368, height));
            click(window, 210., height as f32 - 32.);
            assert_eq!(action.take(), "cancel");
            click(window, 291., height as f32 - 32.);
            assert_eq!(action.take(), "save");
        }
    }

    #[test]
    fn settings_and_quit_are_clickable_on_the_same_horizontal_line() {
        use slint::{PhysicalSize, platform::WindowEvent};
        use std::cell::Cell;
        use windows_sys::Win32::Foundation::RECT;
        let directory = tempfile::tempdir().unwrap();
        let mut app = test_app(directory.path(), serde_json::json!({"labels":[]}));
        let opened = Rc::new(Cell::new(false));
        let quit = Rc::new(Cell::new(false));
        app.sidebar.on_open_settings({
            let opened = opened.clone();
            move || opened.set(true)
        });
        app.panel.on_quit({
            let quit = quit.clone();
            move || quit.set(true)
        });
        app.sidebar.show().unwrap();
        app.panel.set_notice("设置读取失败\n".repeat(15).into());
        for (height, dpi) in [(900, 96), (700, 144), (300, 96)] {
            let scale = |dip: i32| (dip * dpi + 48) / 96;
            let bar = RECT {
                left: 0,
                top: 40,
                right: scale(216),
                bottom: 40 + height,
            };
            let area = RECT { right: 1920, ..bar };
            let sidebar = app.sidebar.window();
            sidebar.dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: dpi as f32 / 96.,
            });
            sidebar.set_size(PhysicalSize::new(bar.right as u32, height as u32));
            let y = height as f32 * 96. / dpi as f32 - 29.;
            click(sidebar, 184., y);
            assert!(opened.replace(false));
            app.open_settings();
            let panel = app.panel_anchor.bounds(bar, area, SETTINGS_HEIGHT, scale);
            assert_eq!((panel.left, panel.bottom), (bar.right, bar.bottom));
            assert!(panel.top >= area.top);
            let window = app.panel.window();
            window.dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: dpi as f32 / 96.,
            });
            window.set_size(PhysicalSize::new(
                (panel.right - panel.left) as u32,
                (panel.bottom - panel.top) as u32,
            ));
            click(
                window,
                48.,
                y - (panel.top - bar.top) as f32 * 96. / dpi as f32,
            );
            assert!(quit.replace(false));
            app.close_panel();
        }
    }

    #[test]
    fn label_drag_preview_and_insertion_line_render_independently() {
        let directory = tempfile::tempdir().unwrap();
        let app = test_app(
            directory.path(),
            serde_json::json!({"labels": [
                {"id":"one", "title":"First label"},
                {"id":"two", "title":"Second label"}
            ]}),
        );
        app.refresh();
        app.sidebar.show().unwrap();
        app.sidebar
            .window()
            .set_size(slint::PhysicalSize::new(216, 600));
        let row = app.sidebar.get_labels().row_data(0).unwrap();
        let preview = LabelPreview::new().unwrap();
        preview.set_label_data(row.clone());
        preview.window().set_size(slint::PhysicalSize::new(178, 49));
        let pixels = preview.window().take_snapshot().unwrap();
        let pixel_at = |x: usize, y: usize| pixels.as_slice()[y * 178 + x];
        assert_eq!(pixel_at(2, 0).a, 0);
        let face = pixel_at(140, 9);
        assert_eq!((face.r, face.g, face.b, face.a), (255, 219, 104, 255));
        assert_eq!(pixel_at(172, 22).a, 255);

        app.sidebar.set_dragging_label(row.id);
        app.sidebar.set_drop_slot(2);
        let line_present = || {
            app.sidebar
                .window()
                .take_snapshot()
                .unwrap()
                .as_slice()
                .iter()
                .filter(|pixel| (pixel.r, pixel.g, pixel.b) == (145, 103, 28))
                .take(30)
                .count()
                == 30
        };
        assert!(line_present());
        app.sidebar.set_drop_slot(-1);
        assert!(!line_present());
    }

    #[test]
    fn panel_task_edits_keep_existing_options_and_store_multiple_crons() {
        let directory = tempfile::tempdir().unwrap();
        let settings = serde_json::json!({
            "labels": [{"id":"label", "title":"工作", "tasks":[
                {"id":"check", "title":"检查", "program":"cmd.exe",
                 "args":["/c","echo a b"], "plugin":{"alarm":{"sound":true}}}
            ]}]
        });
        let path = directory.path().join("labels.json");
        std::fs::write(&path, settings.to_string()).unwrap();
        let mut app = test_app(directory.path(), settings);
        app.workspace.editing = true;
        app.edit_task("check");
        let mut form = app.panel.get_task_form();
        assert_eq!(form.arguments, "/c\necho a b");
        form.title = "运行检查".into();
        form.arguments = "/c\necho new args".into();
        form.update_status = true;
        form.complete_on_start = true;
        app.save_task_edit(form);
        assert!(!app.panel.get_task_form_open());
        app.edit_task("");
        app.save_task_edit(TaskForm {
            title: "第二项".into(),
            program: "notepad.exe".into(),
            ..Default::default()
        });
        assert!(!app.panel.get_task_form_open());
        app.change_completion(3, 2);
        app.add_cron();
        app.add_cron();
        app.edit_cron(0, "0 14 * * mon");
        app.edit_cron(1, "24 16 * * tue");
        assert!(
            app.panel
                .get_cron_rows()
                .row_data(0)
                .unwrap()
                .next
                .contains("周一 14:00")
        );
        app.save_crons();
        assert_eq!(app.panel.get_schedule_summary(), "2 个计划");
        app.show_plan(true);
        app.edit_cron(0, "invalid");
        app.save_crons();
        assert!(app.panel.get_plan_open());
        assert!(!app.panel.get_note_error().is_empty());
        app.show_plan(false);
        assert!(!app.panel.get_plan_open());
        assert_eq!(
            app.panel.get_cron_rows().row_data(0).unwrap().expression,
            "0 14 * * MON"
        );
        assert!(app.panel.get_note_error().is_empty());
        app.change_label_color(2);
        let saved = Config::load(&path).unwrap();
        let label = saved.label("label").unwrap();
        assert_eq!(label.color as i32, 2);
        assert_eq!(label.tasks.len(), 2);
        let task = &label.tasks[0];
        assert_eq!(task.title, "运行检查");
        assert_eq!(task.args, ["/c", "echo new args"]);
        assert!(task.update_status && task.complete_on == config::CompleteOn::Start);
        assert!(task.plugin.as_ref().unwrap().alarm.sound);
        assert!(matches!(
            label.complete_when,
            Some(config::CompletionRule::AtLeast { count: 2 })
        ));
        assert_eq!(label.reset_cron.as_ref().unwrap().entries().len(), 2);
    }

    #[test]
    fn editing_temporarily_pins_detail_without_changing_previous_pin() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = test_app(
            directory.path(),
            serde_json::json!({
                "labels": [{"id":"label", "title":"Note", "type":"note"}],
            }),
        );
        app.toggle_edit();
        assert!(app.panel.get_editing() && app.panel.get_pinned());
        app.toggle_edit();
        assert!(!app.panel.get_editing() && !app.panel.get_pinned());
        app.toggle_panel_pin();
        app.toggle_edit();
        app.toggle_edit();
        assert!(!app.panel.get_editing() && app.panel.get_pinned());
    }

    #[test]
    fn consecutive_labels_start_with_their_own_title_in_the_reused_editor() {
        use config::LabelKind;
        use slint::platform::{Key, WindowEvent};

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("labels.json");
        let settings = serde_json::json!({"labels":[]});
        fs::write(&path, settings.to_string()).unwrap();
        let app = test_app(directory.path(), settings);
        let panel = app.panel.clone_strong();
        panel.on_note_edit_title(|text| with_app(|app| app.note_edit_title(text.as_str())));
        APP.set(Some(app));
        let window = panel.window();
        let type_key = |text: slint::SharedString| {
            window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text });
        };
        for (kind, y, initial) in [
            (LabelKind::Note, 88., "新建记事本"),
            (LabelKind::Task, 26., "新建任务"),
        ] {
            for suffix in ["甲", "乙"] {
                with_app(|app| app.add_label(kind));
                window.set_size(slint::PhysicalSize::new(368, 515));
                assert_eq!(panel.get_heading(), initial);
                click(window, 60., y);
                type_key(Key::End.into());
                type_key(suffix.into());
                assert_eq!(panel.get_heading().as_str(), format!("{initial}{suffix}"));
            }
        }
        APP.set(None);
        let saved = Config::load(&path).unwrap();
        let titles: Vec<_> = saved
            .labels
            .iter()
            .map(|label| label.title.as_str())
            .collect();
        assert_eq!(
            titles,
            ["新建记事本甲", "新建记事本乙", "新建任务甲", "新建任务乙"]
        );
    }

    #[test]
    fn create_buttons_open_distinct_editors_and_colors_are_available_outside_editing() {
        use config::LabelKind;
        let directory = tempfile::tempdir().unwrap();
        let settings = serde_json::json!({"labels":[{"id":"label","title":"已有"}]});
        let path = directory.path().join("labels.json");
        std::fs::write(&path, settings.to_string()).unwrap();
        let mut app = test_app(directory.path(), settings);
        app.workspace.page = labels::Page::Notes;
        app.add_label(LabelKind::Note);
        let note = app.selected.clone().unwrap();
        assert!(app.panel.get_note() && app.panel.get_editing());
        assert_eq!(app.visible_label_ids(), vec![note.clone()]);
        app.note_edit_title("清单");
        app.toggle_edit();
        app.change_label_color(3);
        assert_eq!(app.panel.get_palette(), 3);
        assert!(!app.panel.get_editing());
        app.add_label(LabelKind::Task);
        assert!(app.panel.get_editing() && !app.panel.get_note());
        assert_ne!(app.selected.as_ref(), Some(&note));
        app.change_label_color(4);
        let task_id = app.selected.clone().unwrap();
        app.prefs.labels.trash.insert(task_id);
        app.change_label_color(1);
        let saved: serde_json::Value = config::read_json(&path).unwrap();
        assert_eq!(saved["labels"][1]["type"], "note");
        assert_eq!(saved["labels"][1]["title"], "清单");
        assert_eq!(saved["labels"][1]["color"], "purple");
        assert_eq!(saved["labels"][2]["type"], "task");
        assert_eq!(saved["labels"][2]["color"], "blue");
    }

    #[test]
    fn only_configured_task_runs_update_the_label_status() {
        let directory = tempfile::tempdir().unwrap();
        let mut settings = serde_json::json!({
            "labels": [{
                "id": "label", "title": "Label", "tasks": [
                    {"id": "lookup", "title": "Lookup", "program": "cmd.exe"},
                    {"id": "build", "title": "Build", "program": "cmd.exe", "update_status": true}
                ]
            }]
        });
        let mut app = test_app(directory.path(), settings.clone());

        let (lookup_key, lookup) = app.task(0).unwrap();
        let (build_key, build) = app.task(1).unwrap();
        let result = |ok| tasks::ResultView {
            ok,
            text: "output".into(),
        };
        app.results.insert(
            lookup_key.clone(),
            (
                lookup.clone(),
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        assert!(!app.status_update_running("label"));
        app.finish_task(lookup_key, lookup, result(false));
        assert!(!app.prefs.statuses.contains_key("label"));

        app.results.insert(
            build_key.clone(),
            (
                build.clone(),
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        assert!(app.status("label", Status::Pending) == Status::Working);
        app.finish_task(build_key.clone(), build.clone(), result(true));
        assert!(app.status("label", Status::Pending) == Status::Done);
        app.finish_task(build_key.clone(), build.clone(), result(false));
        assert!(app.status("label", Status::Pending) == Status::Failed);

        // A new configuration takes effect even for a command that is still running.
        app.results.insert(
            build_key.clone(),
            (
                build.clone(),
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        app.shown_result = Some(build_key.clone());
        settings["labels"][0]["tasks"][1]["update_status"] = false.into();
        fs::write(app.directory.join("labels.json"), settings.to_string()).unwrap();
        app.reload();
        assert!(!app.status_update_running("label"));
        app.finish_task(build_key, build, result(true));
        assert!(app.status("label", Status::Pending) == Status::Failed);
        assert_eq!(app.panel.get_output(), "output");
    }

    #[test]
    fn all_tasks_must_succeed_using_the_current_task_configurations() {
        let directory = tempfile::tempdir().unwrap();
        let mut settings = serde_json::json!({
            "labels": [{
                "id": "label", "title": "Build", "complete_when": {"mode":"all"},
                "tasks": [
                    {"id":"check","title":"Check","program":"cmd.exe","update_status":true},
                    {"id":"pack","title":"Pack","program":"cmd.exe","complete_on":"start"}
                ]
            }]
        });
        let mut app = test_app(directory.path(), settings.clone());
        let (check_key, check) = app.task(0).unwrap();
        let (pack_key, pack) = app.task(1).unwrap();
        let result = |ok| tasks::ResultView {
            ok,
            text: String::new(),
        };
        app.results.insert(
            check_key.clone(),
            (
                check.clone(),
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        assert!(app.status("label", Status::Pending) == Status::Pending);
        app.finish_task(check_key.clone(), check, result(true));
        app.finish_task(pack_key.clone(), pack.clone(), result(false));
        assert!(app.status("label", Status::Pending) == Status::Pending);

        app.results.clear();
        app.prefs = config::read_json(&app.directory.join("preferences.json")).unwrap();
        app.refresh();
        assert_eq!(app.panel.get_tasks().row_data(0).unwrap().state, "完成");
        assert_eq!(app.panel.get_tasks().row_data(1).unwrap().state, "");

        settings["labels"][0]["tasks"][0]["args"] = serde_json::json!(["/d", "/c", "ver"]);
        fs::write(app.directory.join("labels.json"), settings.to_string()).unwrap();
        app.reload();
        let (_, check) = app.task(0).unwrap();
        app.finish_task(pack_key, pack, result(true));
        assert!(app.status("label", Status::Pending) == Status::Pending);
        app.finish_task(check_key, check, result(true));
        assert!(app.status("label", Status::Pending) == Status::Done);
    }

    #[test]
    fn selected_tasks_include_plugin_results_and_ignore_other_tasks() {
        let directory = tempfile::tempdir().unwrap();
        let settings = serde_json::json!({
            "labels": [{
                "id":"label","title":"Build","complete_when":{"mode":"selected","tasks":["check","notify"]},
                "tasks": [
                    {"id":"check","title":"Check","program":"cmd.exe"},
                    {"id":"optional","title":"Optional","program":"cmd.exe","update_status":true},
                    {"id":"notify","title":"Notify","program":"powershell.exe","plugin":{},"args":[
                        "-NoProfile","-NonInteractive","-Command",
                        "[Console]::WriteLine('{\"jsonrpc\":\"2.0\",\"method\":\"task.state\",\"params\":{\"state\":\"done\"}}')"
                    ]}
                ]
            }]
        });
        let mut app = test_app(directory.path(), settings);
        let finish = |app: &mut App, index, ok| {
            let (key, task) = app.task(index).unwrap();
            app.finish_task(
                key,
                task,
                tasks::ResultView {
                    ok,
                    text: String::new(),
                },
            );
        };
        finish(&mut app, 1, false);
        finish(&mut app, 0, true);
        assert!(app.status("label", Status::Pending) == Status::Pending);
        app.run_task(2);
        let timeout = Instant::now() + Duration::from_secs(10);
        while app.status("label", Status::Pending) != Status::Done {
            app.tick_plugins();
            assert!(
                Instant::now() < timeout,
                "plugin did not complete the label"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.prefs.completion_met(app.config.label("label").unwrap()));
    }

    #[test]
    fn any_four_of_five_distinct_successes_complete_a_label() {
        let directory = tempfile::tempdir().unwrap();
        let tasks = (1..=5).map(|id| {
            serde_json::json!({"id":id.to_string(),"title":format!("Task {id}"),"program":"cmd.exe"})
        }).collect::<Vec<_>>();
        let mut app = test_app(
            directory.path(),
            serde_json::json!({
                "labels": [{"id":"label","title":"Build","complete_when":{"mode":"at_least","count":4},"tasks":tasks}]
            }),
        );
        let finish = |app: &mut App, index, ok| {
            let (key, task) = app.task(index).unwrap();
            app.finish_task(
                key,
                task,
                tasks::ResultView {
                    ok,
                    text: String::new(),
                },
            );
        };
        for index in [4, 0, 2, 4] {
            finish(&mut app, index, true);
            assert!(app.status("label", Status::Pending) == Status::Pending);
        }
        finish(&mut app, 1, false);
        assert!(app.status("label", Status::Pending) == Status::Pending);
        finish(&mut app, 3, true);
        assert!(app.status("label", Status::Pending) == Status::Done);
    }

    #[test]
    fn an_active_plugin_can_report_new_progress_after_a_label_reset() {
        use slint::{
            LogicalPosition, PhysicalSize,
            platform::{PointerEventButton, WindowEvent},
        };
        let directory = tempfile::tempdir().unwrap();
        let mut app = test_app(
            directory.path(),
            serde_json::json!({
                "labels": [{
                    "id":"label","title":"Build","tasks": [{
                    "id":"notify","title":"Notify","program":"powershell.exe","plugin":{},"update_status":true,"args":[
                            "-NoProfile","-NonInteractive","-Command",r#"
                        [Console]::WriteLine('{"jsonrpc":"2.0","method":"controls.set","params":{"items":[{"id":"status","type":"label","row":1,"column":1,"text":"Ready","hover":"Awaiting confirmation"},{"id":"ack","type":"button","row":2,"column":2,"text":"Confirm","action":{"type":"message","message":{"operation":"ack"}}}]}}')
                        [Console]::WriteLine('{"jsonrpc":"2.0","id":10,"method":"controls.set","params":{"items":[{"id":"status","type":"label","row":2,"column":2,"text":"Conflict"}]}}')
                        $conflict = [Console]::ReadLine() | ConvertFrom-Json
                        if ($conflict.id -ne 10 -or $conflict.error.code -ne -32602) { exit 6 }
                        $ack = [Console]::ReadLine() | ConvertFrom-Json
                        if ($ack.method -ne 'controls.action' -or $ack.params.id -ne 'ack' -or $ack.params.message.operation -ne 'ack') { exit 7 }
                        [Console]::WriteLine('[{"jsonrpc":"2.0","method":"controls.remove","params":{"ids":["ack"]}},{"jsonrpc":"2.0","method":"controls.set","params":{"items":[{"id":"status","type":"label","row":1,"column":2,"text":"Confirmed"}]}},{"jsonrpc":"2.0","method":"task.state","params":{"state":"working"}}]')
                        [Console]::ReadLine() | Out-Null
                        "#
                        ]
                    }]
                }]
            }),
        );
        let clicked = Rc::new(RefCell::new(None));
        let selection = clicked.clone();
        app.panel.on_control_click(move |task, id| {
            *selection.borrow_mut() = Some((task, id));
        });
        app.run_task(0);
        let wait_for_controls = |app: &mut App, count| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                app.tick_plugins();
                let row = app.panel.get_tasks().row_data(0).unwrap();
                if row.controls.row_count() == count {
                    return row;
                }
                assert!(Instant::now() < deadline, "plugin controls did not update");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let row = wait_for_controls(&mut app, 2);
        assert!(!row.alarm && row.running);
        assert!(app.status("label", Status::Pending) == Status::Working);
        let later = Local::now().fixed_offset() + chrono::Days::new(2);
        app.reset_labels_at(&later);
        assert!(app.status("label", Status::Working) == Status::Pending);
        assert!(app.panel.get_tasks().row_data(0).unwrap().running);
        assert_eq!(
            app.panel
                .get_tasks()
                .row_data(0)
                .unwrap()
                .controls
                .row_count(),
            2
        );
        assert_eq!((row.control_rows, row.control_columns), (2, 2));
        assert_eq!(
            row.controls.row_data(0).unwrap().hover,
            "Awaiting confirmation"
        );
        app.panel.show().unwrap();
        let window = app.panel.window();
        window.set_size(PhysicalSize::new(368, 430));
        let hint_visible = || {
            window
                .take_snapshot()
                .unwrap()
                .as_slice()
                .iter()
                .filter(|pixel| (pixel.r, pixel.g, pixel.b) == (43, 43, 39))
                .take(100)
                .count()
                == 100
        };
        assert!(!hint_visible());
        window.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(52., 187.),
        });
        assert!(hint_visible());
        let position = LogicalPosition::new(225., 222.);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        assert!(!hint_visible());
        window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        let (task, button) = clicked
            .borrow_mut()
            .take()
            .expect("button in second row and column");
        app.control_click(&task, &button);
        let row = wait_for_controls(&mut app, 1);
        assert!(!row.alarm && row.running);
        assert!(app.status("label", Status::Pending) == Status::Working);
        let control = row.controls.row_data(0).unwrap();
        assert_eq!((control.row, control.column), (1, 2));
        assert_eq!(control.text, "Confirmed");
    }

    #[test]
    fn scheduled_reset_clears_previous_results_and_preserves_running_tasks() {
        let directory = tempfile::tempdir().unwrap();
        let mut app = test_app(
            directory.path(),
            serde_json::json!({
                "labels": [{
                    "id":"label","title":"Tasks","status":"done","tasks":[
                        {"id":"completed","title":"Completed","program":"cmd.exe","update_status":true},
                        {"id":"running","title":"Running","program":"cmd.exe","update_status":true}
                    ]
                }]
            }),
        );
        let (completed_key, completed) = app.task(0).unwrap();
        let (running_key, running) = app.task(1).unwrap();
        app.results.insert(
            completed_key.clone(),
            (
                completed,
                TaskState::Finished(tasks::ResultView {
                    ok: true,
                    text: "previous day".into(),
                }),
            ),
        );
        app.results.insert(
            running_key.clone(),
            (
                running,
                TaskState::Running {
                    current_period: true,
                },
            ),
        );
        app.shown_result = Some(completed_key.clone());
        let before = Utc.with_ymd_and_hms(2026, 12, 7, 23, 59, 59).unwrap();
        app.reset_labels_at(&before);
        assert!(app.status("label", Status::Done) == Status::Working);
        app.reset_labels_at(&(before + chrono::TimeDelta::seconds(1)));
        assert!(app.status("label", Status::Done) == Status::Pending);
        assert!(app.shown_result.is_none());
        assert!(!app.results.contains_key(&completed_key));
        assert!(matches!(
            app.results[&running_key].1,
            TaskState::Running {
                current_period: false
            }
        ));
    }
}
