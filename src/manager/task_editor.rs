use super::*;
use crate::{
    CronRow, TaskForm,
    config::{AlarmOptions, CompleteOn, CompletionRule, Label, Task},
    monitor::{HttpMonitor, Method},
    notes, reset,
};
use chrono::Datelike;

fn load_alarm_form(form: &mut TaskForm, task: Option<&Task>) {
    let options = task.map(Task::alarm_options).unwrap_or_default();
    form.alarm_cron = task
        .and_then(|task| task.alarm_cron.as_ref())
        .map(|s| {
            s.entries()
                .iter()
                .map(reset::Schedule::expression)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
        .into();
    form.follow_label = options.follow_label;
    form.glow = options.screen_glow;
    form.sound = options.sound;
    form.duration_ms = options.sound_duration_ms.to_string().into();
    let monitor = task.and_then(|task| task.http_monitor.as_ref());
    form.monitor_enabled = monitor.is_some_and(|spec| spec.enabled);
    let defaults = HttpMonitor::default();
    let monitor = monitor.unwrap_or(&defaults);
    form.post = monitor.method == Method::Post;
    form.url = monitor.url.as_str().into();
    if !monitor.params.is_empty() {
        form.params = json!(monitor.params).to_string().into();
    }
    if !monitor.headers.is_empty() {
        form.headers = json!(monitor.headers).to_string().into();
    }
    if let Some(body) = &monitor.body {
        form.body = body.to_string().into();
    }
    form.interval = monitor.interval_secs.to_string().into();
    form.timeout = monitor.timeout_secs.to_string().into();
    form.threshold = monitor.failure_threshold.to_string().into();
    form.rule = monitor.rhai.as_str().into();
}

fn save_alarm_form(task: &mut Value, form: &TaskForm) -> io::Result<()> {
    let number = |input: &str, name: &str| {
        input
            .trim()
            .parse::<u32>()
            .map_err(|_| io::Error::other(format!("{name}需要填写整数")))
    };
    let object = |text: &str| {
        if text.trim().is_empty() {
            "{}".to_owned()
        } else {
            text.trim().to_owned()
        }
    };
    let mut schedules = Vec::new();
    for (i, line) in form.alarm_cron.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry = reset::Schedule::parse(line)
            .map_err(|_| io::Error::other(format!("第 {} 行日程需要有效的五段 crontab", i + 1)))?;
        if !schedules.contains(&entry.expression().to_owned()) {
            schedules.push(entry.expression().to_owned());
        }
    }
    let fields = task
        .as_object_mut()
        .ok_or_else(|| io::Error::other("任务配置无效"))?;
    if schedules.is_empty() {
        fields.remove("alarm_cron");
    } else {
        fields.insert(
            "alarm_cron".into(),
            if schedules.len() == 1 {
                json!(schedules[0])
            } else {
                json!(schedules)
            },
        );
    }
    if form.monitor_enabled {
        let monitor = HttpMonitor {
            enabled: true,
            url: form.url.trim().into(),
            method: if form.post { Method::Post } else { Method::Get },
            params: serde_json::from_str(&object(&form.params))
                .map_err(|_| io::Error::other("查询参数需要 JSON 对象"))?,
            headers: serde_json::from_str(&object(&form.headers))
                .map_err(|_| io::Error::other("请求头需要 JSON 对象，值为字符串"))?,
            body: if form.post && !form.body.trim().is_empty() {
                Some(
                    serde_json::from_str(&form.body)
                        .map_err(|_| io::Error::other("请求体需要有效的 JSON"))?,
                )
            } else {
                None
            },
            interval_secs: number(&form.interval, "轮询间隔")?,
            timeout_secs: number(&form.timeout, "超时")?,
            failure_threshold: number(&form.threshold, "连续失败次数")?,
            rhai: form.rule.trim().into(),
        };
        fields.insert("http_monitor".into(), json!(monitor));
    } else if let Some(Value::Object(saved)) = fields.get_mut("http_monitor") {
        // Pausing keeps the last validated request, not an unfinished edit.
        saved.insert("enabled".into(), json!(false));
    }
    if !schedules.is_empty() || form.monitor_enabled || fields.contains_key("alarm") {
        let duration = if form.sound {
            number(&form.duration_ms, "响铃时长")?
        } else {
            form.duration_ms.parse().unwrap_or(3000)
        };
        if form.sound && duration == 0 {
            return Err(io::Error::other("响铃时长需大于 0 毫秒"));
        }
        fields.insert(
            "alarm".into(),
            json!(AlarmOptions {
                follow_label: form.follow_label,
                screen_glow: form.glow,
                sound: form.sound,
                sound_duration_ms: duration
            }),
        );
    }
    Ok(())
}

impl App {
    fn editable_task_label(&self) -> Option<&Label> {
        let id = self.editable_label_id()?;
        self.config
            .label(&id)
            .filter(|label| label.kind == LabelKind::Task)
    }

    pub(super) fn load_task_settings(&mut self) {
        let Some(label) = self.editable_task_label() else {
            return;
        };
        self.workspace.cron_draft = label
            .reset_cron
            .as_ref()
            .into_iter()
            .flat_map(|schedules| schedules.entries())
            .map(|schedule| schedule.expression().to_owned())
            .collect();
        self.panel
            .set_schedule_summary(schedule_summary(&self.workspace.cron_draft).into());
        self.sync_completion_controls();
        self.sync_cron_rows();
    }

    pub(crate) fn show_plan(&mut self, open: bool) {
        if self.editable_task_label().is_none() || self.panel.get_task_form_open() {
            return;
        }
        // Always start from the saved schedules. Closing discards only the draft.
        self.load_task_settings();
        self.panel.set_plan_open(open);
        self.note_result(Ok(()));
    }

    fn sync_completion_controls(&self) {
        let Some(label) = self.editable_task_label() else {
            return;
        };
        let (mode, count) = match &label.complete_when {
            None => (0, 1),
            Some(CompletionRule::All {}) => (1, 1),
            Some(CompletionRule::Selected { .. }) => (2, 1),
            Some(CompletionRule::AtLeast { count }) => (3, *count),
        };
        self.panel.set_completion_mode(mode);
        self.panel.set_completion_count(count as i32);
    }

    pub(crate) fn edit_task(&mut self, id: &str) {
        let Some(label) = self.editable_task_label() else {
            return;
        };
        let current = label.tasks.iter().find(|task| task.id == id);
        let mut form = if id.is_empty() {
            TaskForm {
                counts: true,
                ..Default::default()
            }
        } else if let Some(task) = current {
            TaskForm {
                title: task.title.as_str().into(),
                program: task.program.as_str().into(),
                arguments: task.args.join("\n").into(),
                cwd: task
                    .cwd
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default()
                    .into(),
                update_status: task.update_status,
                complete_on_start: task.complete_on == CompleteOn::Start,
                counts: label.required_tasks().any(|task| task.id == id),
                ..Default::default()
            }
        } else {
            return;
        };
        load_alarm_form(&mut form, current);
        self.workspace.task_being_edited = Some(id.to_owned());
        self.panel.set_creating_task(id.is_empty());
        self.panel.set_task_form(form);
        self.panel.set_task_form_open(true);
        self.note_result(Ok(()));
    }

    pub(crate) fn cancel_task_edit(&mut self) {
        self.workspace.task_being_edited = None;
        self.panel.set_task_form_open(false);
        self.note_result(Ok(()));
    }

    pub(crate) fn browse_task_path(&mut self, folder: bool) {
        if self.workspace.task_being_edited.is_none() {
            return;
        }
        let result = if folder {
            choose_directory(self.panel_handle)
        } else {
            notes::choose_program(self.panel_handle)
        };
        if let Some(click_away) = &self.click_away {
            click_away.take_dismissal();
        }
        match result {
            Ok(Some(path)) => {
                let mut form = self.panel.get_task_form();
                let path = path.to_string_lossy().into_owned().into();
                if folder {
                    form.cwd = path;
                } else {
                    form.program = path;
                }
                self.panel.set_task_form(form);
            }
            Ok(None) => {}
            Err(error) => self.note_result(Err(error)),
        }
    }

    pub(crate) fn save_task_edit(&mut self, form: TaskForm) {
        let Some(label_id) = self.editable_task_label().map(|label| label.id.clone()) else {
            return;
        };
        let Some(current_id) = self.workspace.task_being_edited.as_deref() else {
            return;
        };
        let creating = current_id.is_empty();
        let task_id = if creating {
            format!("task-{}", chrono::Utc::now().timestamp_micros())
        } else {
            current_id.to_owned()
        };
        let result = self.edit_selected_config(&label_id, |label| {
            let tasks = label
                .as_object_mut()
                .unwrap()
                .entry("tasks")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| io::Error::other("任务列表无效"))?;
            if creating {
                tasks.push(json!({"id": task_id}));
            }
            let task = tasks
                .iter_mut()
                .find(|task| task["id"].as_str() == Some(&task_id))
                .ok_or_else(|| io::Error::other("找不到此任务"))?;
            task["title"] = json!(form.title.trim());
            task["program"] = json!(form.program.trim());
            save_alarm_form(task, &form)?;
            let existing: Vec<String> = task["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            if existing.join("\n") != form.arguments.as_str() {
                let arguments: Vec<_> = if form.arguments.is_empty() {
                    Vec::new()
                } else {
                    form.arguments.as_str().split('\n').collect()
                };
                task["args"] = json!(arguments);
            }
            task["cwd"] = if form.cwd.trim().is_empty() {
                Value::Null
            } else {
                json!(form.cwd.trim())
            };
            task["update_status"] = json!(form.update_status);
            task["complete_on"] = json!(if form.complete_on_start {
                CompleteOn::Start
            } else {
                CompleteOn::Exit
            });
            if label["complete_when"]["mode"] == "selected" {
                let selected = label["complete_when"]["tasks"]
                    .as_array_mut()
                    .ok_or_else(|| io::Error::other("指定任务的完成条件无效"))?;
                selected.retain(|id| id.as_str() != Some(&task_id));
                if form.counts {
                    selected.push(json!(task_id));
                }
            }
            Ok(())
        });
        if result.is_ok() {
            self.cancel_task_edit();
            self.prefs.prune_completions(&self.config);
            self.reconcile_monitored_tasks();
            self.checked_reset_minute = None;
            self.check_scheduled_resets();
            self.save_preferences();
            self.refresh();
        }
        self.note_result(result);
    }

    pub(crate) fn change_completion(&mut self, mode: i32, count: i32) {
        let Some(label) = self.editable_task_label() else {
            return;
        };
        let id = label.id.clone();
        let rule = match mode {
            0 => Value::Null,
            1 => json!({"mode":"all"}),
            2 if matches!(&label.complete_when, Some(CompletionRule::Selected { .. })) => return,
            2 => {
                json!({"mode":"selected", "tasks": label.tasks.iter().map(|task| &task.id).collect::<Vec<_>>()})
            }
            3 if count > 0 && count as usize <= label.tasks.len() => {
                json!({"mode":"at_least", "count":count})
            }
            _ => return,
        };
        let result = self.edit_label_property(&id, "complete_when", rule);
        if result.is_ok() {
            self.prefs.prune_completions(&self.config);
            self.save_preferences();
            self.sync_completion_controls();
        }
        self.note_result(result);
    }

    fn sync_cron_rows(&self) {
        self.panel.set_cron_rows(model(
            self.workspace
                .cron_draft
                .iter()
                .map(|entry| cron_row(entry))
                .collect(),
        ));
    }

    pub(crate) fn edit_cron(&mut self, index: i32, text: &str) {
        if let Some(draft) = self.workspace.cron_draft.get_mut(index as usize) {
            draft.clear();
            draft.push_str(text);
            self.panel
                .get_cron_rows()
                .set_row_data(index as usize, cron_row(text));
        }
    }

    pub(crate) fn add_cron(&mut self) {
        self.workspace.cron_draft.push(String::new());
        self.sync_cron_rows();
    }

    pub(crate) fn remove_cron(&mut self, index: i32) {
        if (index as usize) < self.workspace.cron_draft.len() {
            self.workspace.cron_draft.remove(index as usize);
            self.sync_cron_rows();
        }
    }

    pub(crate) fn save_crons(&mut self) {
        let Some(id) = self.editable_task_label().map(|label| label.id.clone()) else {
            return;
        };
        let result = (|| {
            let mut entries = Vec::new();
            for entry in &self.workspace.cron_draft {
                if entry.trim().is_empty() {
                    continue;
                }
                let schedule = reset::Schedule::parse(entry).map_err(io::Error::other)?;
                let expression = schedule.expression().to_owned();
                if !entries.contains(&expression) {
                    entries.push(expression);
                }
            }
            let value = match entries.as_slice() {
                [] => Value::Null,
                [entry] => json!(entry),
                _ => json!(entries),
            };
            self.edit_label_property(&id, "reset_cron", value)?;
            self.check_scheduled_resets();
            self.load_task_settings();
            self.panel.set_plan_open(false);
            Ok(())
        })();
        self.note_result(result);
    }
}

pub(crate) fn next_alarm(text: &str) -> slint::SharedString {
    let now = Local::now();
    let mut dates = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(schedule) = reset::Schedule::parse(line) else {
            return "检查 crontab".into();
        };
        dates.extend(schedule.next(&now));
    }
    dates
        .into_iter()
        .min()
        .map(|d| format!("下次 {}", d.format("%m-%d %H:%M")).into())
        .unwrap_or_default()
}

fn cron_row(expression: &str) -> CronRow {
    let next = if expression.trim().is_empty() {
        String::new()
    } else if let Ok(schedule) = reset::Schedule::parse(expression) {
        schedule.next(&Local::now()).map_or_else(
            || "暂无下次重置时间".into(),
            |date| {
                let day = ["一", "二", "三", "四", "五", "六", "日"]
                    [date.weekday().num_days_from_monday() as usize];
                format!("{} 周{day} {}", date.format("%m-%d"), date.format("%H:%M"))
            },
        )
    } else {
        "等待有效的 crontab".into()
    };
    CronRow {
        expression: expression.into(),
        next: next.into(),
    }
}

fn schedule_summary(entries: &[String]) -> String {
    let expression = match entries {
        [] => return "未设置".into(),
        [entry] => entry,
        _ => return format!("{} 个计划", entries.len()),
    };
    let fields = expression.split_whitespace().collect::<Vec<_>>();
    if let [minute, hour, "*", "*", day] = fields.as_slice()
        && let (Ok(m), Ok(h)) = (minute.parse::<u8>(), hour.parse::<u8>())
    {
        let repeat = match *day {
            "*" => "每天",
            "MON-FRI" | "1-5" => "工作日",
            "MON" | "1" => "周一",
            "TUE" | "2" => "周二",
            "WED" | "3" => "周三",
            "THU" | "4" => "周四",
            "FRI" | "5" => "周五",
            "SAT" | "6" => "周六",
            "SUN" | "0" | "7" => "周日",
            _ => return expression.clone(),
        };
        return format!("{repeat} {h:02}:{m:02}");
    }
    expression.clone()
}

fn choose_directory(
    owner: windows_sys::Win32::Foundation::HWND,
) -> io::Result<Option<std::path::PathBuf>> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoTaskMemFree, CoUninitialize,
        },
        UI::Shell::{
            FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
            SIGDN_FILESYSPATH,
        },
    };
    // The dialog and its shell items must be released before leaving the COM apartment.
    let pick = || -> windows::core::Result<_> {
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            dialog.SetOptions(
                dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR,
            )?;
            dialog.Show(Some(HWND(owner)))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = OsString::from_wide(name.as_wide());
            CoTaskMemFree(Some(name.0.cast()));
            Ok(path.into())
        }
    };
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(io::Error::other)?;
    let result = pick();
    unsafe { CoUninitialize() };
    match result {
        Ok(path) => Ok(Some(path)),
        Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
        Err(err) => Err(io::Error::other(err)),
    }
}
