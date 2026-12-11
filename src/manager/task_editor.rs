use super::*;
use crate::{
    CronRow, TaskForm,
    config::{CompleteOn, CompletionRule, Label},
    notes, reset,
};
use chrono::Datelike;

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
        self.sync_completion_controls();
        self.sync_cron_rows();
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
        self.panel.set_completion_count(count.to_string().into());
    }

    pub(crate) fn edit_task(&mut self, id: &str) {
        let Some(label) = self.editable_task_label() else {
            return;
        };
        let form = if id.is_empty() {
            TaskForm {
                counts: true,
                ..Default::default()
            }
        } else if let Some(task) = label.tasks.iter().find(|task| task.id == id) {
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
            }
        } else {
            return;
        };
        self.workspace.task_being_edited = Some(id.to_owned());
        self.panel.set_task_form(form);
        self.panel.set_task_form_open(true);
        self.note_result(Ok(()));
    }

    pub(crate) fn cancel_task_edit(&mut self) {
        self.workspace.task_being_edited = None;
        self.panel.set_task_form_open(false);
        self.note_result(Ok(()));
    }

    pub(crate) fn browse_task_program(&mut self) {
        if self.workspace.task_being_edited.is_none() {
            return;
        }
        let result = notes::choose_program(self.panel_handle);
        if let Some(click_away) = &self.click_away {
            click_away.take_dismissal();
        }
        match result {
            Ok(Some(path)) => {
                let mut form = self.panel.get_task_form();
                form.program = path.to_string_lossy().into_owned().into();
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
            self.save_preferences();
        }
        self.note_result(result);
    }

    pub(crate) fn change_completion(&mut self, mode: i32, count: &str) {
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
            3 => {
                let count = if count.is_empty() {
                    match &label.complete_when {
                        Some(CompletionRule::AtLeast { count }) => *count,
                        _ => 1,
                    }
                } else if let Ok(count) = count.trim().parse::<usize>() {
                    count
                } else {
                    self.note_result(Err(io::Error::other("请输入要完成的任务数量")));
                    return;
                };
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
            self.workspace.cron_draft = entries;
            self.sync_cron_rows();
            Ok(())
        })();
        self.note_result(result);
    }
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
