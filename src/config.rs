use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{HashMap, HashSet},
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
    #[serde(default)]
    pub tasks: Vec<Task>,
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
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginOptions {
    pub alarm: AlarmOptions,
}

#[derive(Clone, Copy, Deserialize)]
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

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompleteOn {
    Start,
    #[default]
    Exit,
}

impl Task {
    fn same_invocation(&self, other: &Self) -> bool {
        self.id == other.id
            && self.program == other.program
            && self.args == other.args
            && self.cwd == other.cwd
            && self.fit_work_area == other.fit_work_area
            && self.plugin.is_some() == other.plugin.is_some()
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

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub auto_hide: bool,
    pub statuses: HashMap<String, Status>,
}

impl Config {
    pub fn matching_task(&self, label_id: &str, task: &Task) -> Option<&Task> {
        self.labels
            .iter()
            .find(|label| label.id == label_id)?
            .tasks
            .iter()
            .find(|preset| preset.same_invocation(task))
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let config: Self = read_json(path)?;
        if let Some(variables) = &config.variables {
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
        for label in &config.labels {
            check_id(&mut labels, &label.id)?;
            check_text(&label.title, "标签标题")?;
            let mut tasks = HashSet::new();
            for task in &label.tasks {
                check_id(&mut tasks, &task.id)?;
                check_text(&task.title, "任务标题")?;
                check_text(&task.program, "任务程序")?;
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
        }
        Ok(config)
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
