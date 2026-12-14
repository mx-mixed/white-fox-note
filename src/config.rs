use crate::reset;
use chrono::{DateTime, TimeZone};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub const EXAMPLE: &str = include_str!("../labels.example.json");

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Pending,
    Working,
    Done,
    Failed,
}

impl Status {
    pub const ALL: [Self; 4] = [Self::Pending, Self::Working, Self::Done, Self::Failed];

    pub fn name(self) -> &'static str {
        match self {
            Self::Pending => "待处理",
            Self::Working => "处理中",
            Self::Done => "已完成",
            Self::Failed => "失败",
        }
    }

    pub fn color(self) -> slint::Color {
        let (r, g, b) = match self {
            Self::Pending => (113, 126, 145),
            Self::Working => (216, 150, 40),
            Self::Done => (62, 143, 113),
            Self::Failed => (190, 79, 64),
        };
        slint::Color::from_rgb_u8(r, g, b)
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub variables: Option<HashMap<String, CommandVariable>>,
    pub labels: Vec<Label>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandVariable {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
}

pub fn is_variable_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: Status,
    #[serde(default, rename = "type")]
    pub kind: LabelKind,
    #[serde(default)]
    pub color: LabelColor,
    #[serde(default)]
    pub tasks: Vec<Task>,
    pub complete_when: Option<CompletionRule>,
    #[serde(default = "reset::Schedules::daily")]
    pub reset_cron: Option<reset::Schedules>,
    #[serde(default)]
    task_settings: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelColor {
    #[default]
    Yellow,
    Green,
    Pink,
    Purple,
    Blue,
    Gray,
    Charcoal,
}

impl LabelColor {
    pub const ALL: [Self; 7] = [
        Self::Yellow,
        Self::Green,
        Self::Pink,
        Self::Purple,
        Self::Blue,
        Self::Gray,
        Self::Charcoal,
    ];
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LabelKind {
    #[default]
    Task,
    Note,
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompletionRule {
    All {},
    Selected { tasks: Vec<String> },
    AtLeast { count: usize },
}

impl Label {
    pub(crate) fn requires(&self, id: &str) -> bool {
        match &self.complete_when {
            Some(CompletionRule::All {} | CompletionRule::AtLeast { .. }) => true,
            Some(CompletionRule::Selected { tasks }) => tasks.iter().any(|task| task == id),
            None => false,
        }
    }

    pub fn required_tasks(&self) -> impl Iterator<Item = &Task> {
        self.tasks.iter().filter(|task| self.requires(&task.id))
    }

    fn completion_target(&self) -> usize {
        match &self.complete_when {
            Some(CompletionRule::AtLeast { count }) => *count,
            _ => self.required_tasks().count(),
        }
    }

    fn validate_completion_rule(&self, task_ids: &HashSet<&str>) -> io::Result<()> {
        let invalid = |reason| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("标签 {} 的 complete_when：{reason}", self.id),
            )
        };
        match &self.complete_when {
            Some(CompletionRule::All {}) if task_ids.is_empty() => {
                Err(invalid("标签至少需要一个任务".to_owned()))
            }
            Some(CompletionRule::AtLeast { count }) if *count == 0 || *count > task_ids.len() => {
                Err(invalid(format!(
                    "count 必须在 1 到标签的任务总数之间（任务数 {}）",
                    task_ids.len()
                )))
            }
            Some(CompletionRule::Selected { tasks }) => {
                if tasks.is_empty() {
                    return Err(invalid("tasks 至少需要一个任务 ID".to_owned()));
                }
                let mut seen = HashSet::new();
                for id in tasks {
                    if !task_ids.contains(id.as_str()) {
                        return Err(invalid(format!("找不到任务 ID {id}")));
                    }
                    if !seen.insert(id) {
                        return Err(invalid(format!("重复的任务 ID {id}")));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub fit_work_area: bool,
    #[serde(default)]
    pub update_status: bool,
    #[serde(default)]
    pub complete_on: CompleteOn,
    pub plugin: Option<PluginOptions>,
    pub alarm_cron: Option<reset::Schedules>,
    pub http_monitor: Option<crate::monitor::HttpMonitor>,
    pub alarm: Option<AlarmOptions>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginOptions {
    pub alarm: AlarmOptions,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AlarmOptions {
    pub follow_label: bool,
    pub screen_glow: bool,
    pub sound: bool,
    pub sound_duration_ms: u32,
}

impl Default for AlarmOptions {
    fn default() -> Self {
        Self {
            follow_label: true,
            screen_glow: false,
            sound: false,
            sound_duration_ms: 3000,
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompleteOn {
    Start,
    #[default]
    Exit,
}

impl Task {
    pub fn alarm_options(&self) -> AlarmOptions {
        self.alarm
            .or_else(|| self.plugin.as_ref().map(|plugin| plugin.alarm))
            .unwrap_or_default()
    }

    fn tracked_by(&self, label: &Label) -> bool {
        label.requires(&self.id) || self.alarm_cron.is_some()
    }

    fn same_invocation(&self, other: &Self) -> bool {
        self.id == other.id
            && self.program == other.program
            && self.args == other.args
            && self.cwd == other.cwd
            && self.fit_work_area == other.fit_work_area
            && self.plugin.is_some() == other.plugin.is_some()
    }

    fn completion_key(&self) -> String {
        // Persist the fingerprint, since arguments may contain secrets.
        let input = serde_json::to_vec(&(
            &self.program,
            &self.args,
            &self.cwd,
            self.fit_work_area,
            self.plugin.is_some(),
            self.complete_on,
        ))
        .expect("task configuration came from JSON");
        ring::digest::digest(&ring::digest::SHA256, &input)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn remote_desktop_address(args: &[String]) -> Option<&str> {
        let [address_arg] = args else {
            return None;
        };
        let address = address_arg.strip_prefix("/v:")?;
        (!address.is_empty() && !address.contains(|c: char| c.is_whitespace() || c.is_control()))
            .then_some(address)
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Deadline {
    period: reset::Period,
    overdue: bool,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub auto_hide: bool,
    pub background: crate::background::Background,
    pub labels: crate::labels::Presentation,
    pub statuses: HashMap<String, Status>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    task_completions: HashMap<String, HashMap<String, String>>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    reset_periods: HashMap<String, reset::Period>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    deadlines: HashMap<String, HashMap<String, Deadline>>,
}

impl Preferences {
    pub fn forget_label(&mut self, id: &str) {
        self.labels.order.retain(|key| key != id);
        self.labels.trash.remove(id);
        self.labels.hidden.remove(id);
        self.statuses.remove(id);
        self.task_completions.remove(id);
        self.reset_periods.remove(id);
        self.deadlines.remove(id);
    }

    pub fn apply_scheduled_resets<Tz: TimeZone>(
        &mut self,
        config: &Config,
        now: &DateTime<Tz>,
    ) -> (bool, HashSet<String>) {
        let mut changed = false;
        let mut reset = HashSet::new();
        for label in &config.labels {
            let Some(schedule) = label
                .reset_cron
                .as_ref()
                .filter(|schedule| label.kind == LabelKind::Task && !schedule.entries().is_empty())
            else {
                changed |= self.reset_periods.remove(&label.id).is_some();
                continue;
            };
            let Some(current) = schedule.period_at(now) else {
                continue;
            };
            match self.reset_periods.entry(label.id.clone()) {
                Entry::Vacant(slot) => {
                    slot.insert(current);
                    changed = true;
                }
                Entry::Occupied(mut slot) if current.should_replace(slot.get()) => {
                    if current.elapsed_since(slot.get()) {
                        self.statuses.insert(label.id.clone(), Status::Pending);
                        self.task_completions.remove(&label.id);
                        reset.insert(label.id.clone());
                    }
                    slot.insert(current);
                    changed = true;
                }
                Entry::Occupied(_) => {}
            }
        }
        (changed, reset)
    }

    pub fn task_completed(&self, label: &Label, task: &Task) -> bool {
        task.tracked_by(label)
            && self
                .task_completions
                .get(&label.id)
                .and_then(|tasks| tasks.get(&task.id))
                .is_some_and(|key| key == &task.completion_key())
    }

    pub fn overdue_since(&self, label: &str, task: &str) -> Option<i64> {
        self.deadlines
            .get(label)
            .and_then(|tasks| tasks.get(task))
            .filter(|d| d.overdue)
            .map(|d| d.period.boundary)
    }

    // Evaluate each boundary once. Restarting, retrying a completed task, or
    // waking from sleep must not replay a deadline that was already satisfied.
    pub fn check_deadlines<Tz: TimeZone>(&mut self, config: &Config, now: &DateTime<Tz>) -> bool {
        let mut next = HashMap::new();
        for label in &config.labels {
            if self.labels.trash.contains(&label.id) {
                continue;
            }
            let mut deadlines = HashMap::new();
            for task in &label.tasks {
                let Some(period) = task.alarm_cron.as_ref().and_then(|s| s.period_at(now)) else {
                    continue;
                };
                let previous = self
                    .deadlines
                    .get(&label.id)
                    .and_then(|tasks| tasks.get(&task.id));
                let in_period = self
                    .reset_periods
                    .get(&label.id)
                    .is_none_or(|reset| period.boundary >= reset.boundary);
                let due = match previous {
                    Some(old) if old.period == period => old.overdue,
                    Some(old) if period.elapsed_since(&old.period) => true,
                    _ => period.boundary.div_euclid(60) == now.timestamp().div_euclid(60),
                };
                let overdue = in_period && due && !self.task_completed(label, task);
                deadlines.insert(task.id.clone(), Deadline { period, overdue });
            }
            if !deadlines.is_empty() {
                next.insert(label.id.clone(), deadlines);
            }
        }
        let changed = next != self.deadlines;
        self.deadlines = next;
        changed
    }

    pub fn completion_met(&self, label: &Label) -> bool {
        let target = label.completion_target();
        target > 0
            && label
                .required_tasks()
                .filter(|task| self.task_completed(label, task))
                .take(target)
                .count()
                == target
    }

    pub fn record_completion(&mut self, label: &Label, task: &Task, complete: bool) -> bool {
        let Some(required) = label.tasks.iter().find(|required| {
            required.tracked_by(label)
                && required.same_invocation(task)
                && required.complete_on == task.complete_on
        }) else {
            return false;
        };
        if !complete {
            let Some(completed) = self.task_completions.get_mut(&label.id) else {
                return false;
            };
            let changed = completed.remove(&task.id).is_some();
            if completed.is_empty() {
                self.task_completions.remove(&label.id);
            }
            return changed;
        }
        let cleared = self
            .deadlines
            .get_mut(&label.id)
            .and_then(|tasks| tasks.get_mut(&task.id))
            .is_some_and(|d| std::mem::take(&mut d.overdue));
        if self.task_completed(label, required) {
            return cleared;
        }
        self.task_completions
            .entry(label.id.clone())
            .or_default()
            .insert(task.id.clone(), required.completion_key());
        true
    }

    pub fn mark_label_complete(&mut self, label: &Label) {
        if self.completion_met(label) {
            self.statuses.insert(label.id.clone(), Status::Done);
        }
    }

    pub fn prune_completions(&mut self, config: &Config) -> bool {
        let mut changed = false;
        self.task_completions.retain(|label_id, completed| {
            let Some(label) = config.label(label_id) else {
                changed = true;
                return false;
            };
            let size = completed.len();
            completed.retain(|id, key| {
                label.tasks.iter().any(|task| {
                    task.id == *id && task.tracked_by(label) && task.completion_key() == *key
                })
            });
            changed |= completed.len() != size;
            !completed.is_empty()
        });
        changed
    }
}

impl Config {
    pub fn label(&self, id: &str) -> Option<&Label> {
        self.labels.iter().find(|label| label.id == id)
    }

    pub fn matching_task(&self, label_id: &str, task: &Task) -> Option<&Task> {
        self.label(label_id)?
            .tasks
            .iter()
            .find(|preset| preset.same_invocation(task))
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let config: Self = read_json(path)?;
        config.validate()?;
        Ok(config)
    }

    pub fn edit_labels(
        path: &Path,
        edit: impl FnOnce(&mut Vec<serde_json::Value>) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut raw: serde_json::Value = read_json(path)?;
        let labels = raw
            .get_mut("labels")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| io::Error::other("labels 必须是数组"))?;
        edit(labels)?;
        let bytes = serde_json::to_vec_pretty(&raw).map_err(io::Error::other)?;
        let config: Self = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        config.validate()?;
        write_atomic(path, &bytes)?;
        Ok(config)
    }

    fn validate(&self) -> io::Result<()> {
        if let Some(variables) = &self.variables {
            for (name, command) in variables {
                if !is_variable_name(name) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("变量名不合法：{name}"),
                    ));
                }
                check_text(&command.program, &format!("变量 {name} 的程序"))?;
            }
        }
        let mut labels = HashSet::new();
        for label in &self.labels {
            check_id(&mut labels, &label.id)?;
            check_text(&label.title, "标签标题")?;
            if label.kind == LabelKind::Note
                && (!label.tasks.is_empty() || label.complete_when.is_some())
            {
                return Err(io::Error::other(format!(
                    "记事标签 {} 不能包含任务",
                    label.id
                )));
            }
            if label.kind == LabelKind::Task && label.task_settings.is_some() {
                return Err(io::Error::other("任务标签请直接填写任务配置"));
            }
            let mut tasks = HashSet::new();
            for task in &label.tasks {
                check_id(&mut tasks, &task.id)?;
                check_text(&task.title, "任务标题")?;
                check_text(&task.program, "任务程序")?;
                if let Some(monitor) = &task.http_monitor {
                    monitor
                        .validate()
                        .map_err(|error| io::Error::other(format!("{} · {error}", task.title)))?;
                }
                if task.plugin.is_some() && task.fit_work_area {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stdio 插件任务不能使用 fit_work_area",
                    ));
                }
                if task.fit_work_area
                    && (!task.program.eq_ignore_ascii_case("mstsc.exe")
                        || Task::remote_desktop_address(&task.args).is_none())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "fit_work_area 需要 mstsc.exe 和唯一的 /v:地址 参数",
                    ));
                }
            }
            label.validate_completion_rule(&tasks)?;
        }
        Ok(())
    }
}

fn check_id<'a>(ids: &mut HashSet<&'a str>, id: &'a str) -> io::Result<()> {
    check_text(id, "ID")?;
    if ids.insert(id) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("重复的 ID：{id}"),
        ))
    }
}

fn check_text(text: &str, field: &str) -> io::Result<()> {
    if text.trim().is_empty() {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{field}不能为空"),
        ))
    } else {
        Ok(())
    }
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn editing_note_metadata_preserves_other_labels_and_validates_before_writing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("labels.json");
        let first = json!({"variables":{},"labels":[
            {"id":"note","title":"New","type":"note"},
            {"id":"task","title":"Check","reset_cron":"0 12 * * *",
                "tasks":[{"id":"run","title":"Run","program":"cmd.exe"}]}
        ]});
        fs::write(&path, first.to_string()).unwrap();
        let edited = Config::edit_labels(&path, |labels| {
            labels[0]["title"] = json!("Saved note");
            labels[0]["reset_cron"] = json!("0 5 * * MON-FRI");
            Ok(())
        })
        .unwrap();
        assert_eq!(edited.label("note").unwrap().title, "Saved note");
        let saved: serde_json::Value = read_json(&path).unwrap();
        assert_eq!(saved["labels"][1], first["labels"][1]);
        assert!(
            Config::edit_labels(&path, |labels| {
                labels[0]["reset_cron"] = json!("not a cron");
                Ok(())
            })
            .is_err()
        );
        assert_eq!(read_json::<serde_json::Value>(&path).unwrap(), saved);
    }

    #[test]
    fn reset_periods_are_independent_and_catch_up_once_after_restart() {
        let local = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
        let time = |day, hour, minute, second| {
            local
                .with_ymd_and_hms(2026, 12, day, hour, minute, second)
                .unwrap()
        };
        let config: Config = serde_json::from_value(json!({"labels": [
            {"id":"daily","title":"Daily","complete_when":{"mode":"all"},
            "tasks":[{"id":"check","title":"Check","program":"cmd.exe"}]},
            {"id":"noon","title":"Noon","reset_cron":"0 12 * * *"},
            {"id":"disabled","title":"Disabled","reset_cron":null}
        ]}))
        .unwrap();
        let daily = config.label("daily").unwrap();
        let mut prefs = Preferences::default();
        prefs.record_completion(daily, &daily.tasks[0], true);
        prefs.mark_label_complete(daily);
        prefs.statuses.insert("noon".into(), Status::Done);
        prefs.statuses.insert("disabled".into(), Status::Done);
        let (changed, reset) = prefs.apply_scheduled_resets(&config, &time(4, 23, 59, 59));
        assert!(changed && reset.is_empty());
        let mut prefs: Preferences =
            serde_json::from_value(serde_json::to_value(prefs).unwrap()).unwrap();
        let (changed, reset) = prefs.apply_scheduled_resets(&config, &time(5, 0, 0, 0));
        assert!(changed);
        assert_eq!(reset, HashSet::from(["daily".into()]));
        assert!(prefs.statuses["daily"] == Status::Pending && !prefs.completion_met(daily));
        assert!(prefs.statuses["noon"] == Status::Done);

        let (_, reset) = prefs.apply_scheduled_resets(&config, &time(8, 12, 5, 0));
        assert_eq!(reset, HashSet::from(["daily".into(), "noon".into()]));
        assert!(prefs.statuses["disabled"] == Status::Done);
        prefs.statuses.insert("daily".into(), Status::Done);
        for now in [time(8, 12, 6, 0), time(7, 8, 0, 0), time(8, 13, 0, 0)] {
            let (changed, reset) = prefs.apply_scheduled_resets(&config, &now);
            assert!(!changed && reset.is_empty());
            assert!(prefs.statuses["daily"] == Status::Done);
        }
    }

    #[test]
    fn changed_cron_starts_at_the_next_scheduled_boundary() {
        let now = |minute| {
            chrono::Utc
                .with_ymd_and_hms(2026, 12, 8, 16, minute, 0)
                .unwrap()
        };
        let mut settings = json!({"labels": [{"id":"daily","title":"Daily"}]});
        let config = serde_json::from_value(settings.clone()).unwrap();
        let mut prefs = Preferences::default();
        prefs.statuses.insert("daily".into(), Status::Done);
        prefs.apply_scheduled_resets(&config, &now(5));
        settings["labels"][0]["reset_cron"] = json!("*/10 * * * *");
        let config = serde_json::from_value(settings).unwrap();
        assert!(prefs.apply_scheduled_resets(&config, &now(5)).1.is_empty());
        assert!(prefs.statuses["daily"] == Status::Done);
        assert_eq!(
            prefs.apply_scheduled_resets(&config, &now(10)).1,
            HashSet::from(["daily".into()])
        );
    }

    #[test]
    fn completion_conditions_require_real_unique_tasks_in_the_same_label() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("labels.json");
        let mut settings = json!({"labels":[
            {"id":"build","title":"Build","tasks":[{"id":"check","title":"Check","program":"cmd.exe"}]},
            {"id":"other","title":"Other","tasks":[{"id":"extra","title":"Extra","program":"cmd.exe"}]}
        ]});
        for (rule, expected) in [
            (json!({"mode":"all","tasks":["check"]}), "unknown field"),
            (json!({"mode":"at_least","count":0}), "count 必须在 1"),
            (json!({"mode":"at_least","count":2}), "count 必须在 1"),
            (json!({"mode":"selected","tasks":[]}), "至少需要一个任务 ID"),
            (
                json!({"mode":"selected","tasks":["extra"]}),
                "找不到任务 ID extra",
            ),
            (
                json!({"mode":"selected","tasks":["check","check"]}),
                "重复的任务 ID check",
            ),
        ] {
            settings["labels"][0]["complete_when"] = rule;
            fs::write(&path, settings.to_string()).unwrap();
            assert!(
                Config::load(&path)
                    .err()
                    .is_some_and(|err| err.to_string().contains(expected))
            );
        }
        settings["labels"][0]["complete_when"] = json!({"mode":"all"});
        fs::write(&path, settings.to_string()).unwrap();
        assert_eq!(
            Config::load(&path).unwrap().labels[0]
                .required_tasks()
                .count(),
            1
        );
        settings["labels"][0]["tasks"] = json!([]);
        fs::write(&path, settings.to_string()).unwrap();
        assert!(
            Config::load(&path)
                .err()
                .is_some_and(|err| err.to_string().contains("标签至少需要一个任务"))
        );
    }
}
