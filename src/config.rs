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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub labels: Vec<Label>,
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

#[derive(Clone, PartialEq, Eq, Deserialize)]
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
}

impl Task {
    pub fn remote_desktop_address(&self) -> Option<&str> {
        let [address_arg] = self.args.as_slice() else {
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
    pub fn load(path: &Path) -> io::Result<Self> {
        let config: Self = read_json(path)?;
        let mut labels = HashSet::new();
        for label in &config.labels {
            check_id(&mut labels, &label.id)?;
            check_text(&label.title, "标签标题")?;
            let mut tasks = HashSet::new();
            for task in &label.tasks {
                check_id(&mut tasks, &task.id)?;
                check_text(&task.title, "任务标题")?;
                check_text(&task.program, "任务程序")?;
                if task.fit_work_area
                    && (!task.program.eq_ignore_ascii_case("mstsc.exe")
                        || task.remote_desktop_address().is_none())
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
