use crate::config::write_atomic;
use std::{
    fs,
    io::{self, BufRead, BufReader},
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const HOST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/WhiteFox.DisplayWeave.exe"));
const REVISION: &str = env!("DISPLAYWEAVE_REVISION");

pub struct Engine {
    host: Option<(String, Child, Receiver<String>)>,
    retry_at: Instant,
    hint: String,
}

impl Engine {
    pub fn new() -> Self {
        Self {
            host: None,
            retry_at: Instant::now(),
            hint: String::new(),
        }
    }

    pub fn update(&mut self, storage: &Path, device: Option<&str>, pinned: bool) -> &str {
        if let Some((running_on, child, messages)) = &mut self.host {
            if device != Some(running_on.as_str()) {
                child.stdin.take();
            }
            for message in messages.try_iter() {
                match message.as_str() {
                    "ready" => self.hint = "已启用无边框全屏分区".into(),
                    "busy" => self.hint = "独立版 DisplayWeave 正在管理窗口".into(),
                    _ => self.hint = "DisplayWeave 引擎启动失败".into(),
                }
            }
            if let Ok(Some(status)) = child.try_wait() {
                if device == Some(running_on.as_str()) {
                    self.hint = if status.code() == Some(20) {
                        "独立版 DisplayWeave 正在管理窗口".into()
                    } else {
                        format!("DisplayWeave 引擎已退出（{}）", status)
                    };
                }
                self.host = None;
            }
        }
        if let Some(device) = device {
            if self.host.is_none() && Instant::now() >= self.retry_at {
                self.retry_at = Instant::now() + Duration::from_secs(3);
                if let Err(err) = self.start(storage, device) {
                    self.hint = format!("DisplayWeave 启动失败：{err}");
                }
            }
        } else if pinned {
            self.hint = "等待 Windows 分配侧栏空间".into();
        } else {
            self.hint = "自动隐藏时应用可使用整个屏幕".into();
            self.retry_at = Instant::now();
        }
        &self.hint
    }

    fn start(&mut self, storage: &Path, device: &str) -> io::Result<()> {
        let dir = storage.join("engine");
        fs::create_dir_all(&dir)?;
        let binary = dir.join(format!("DisplayWeave-{}.exe", &REVISION[..12]));
        if fs::read(&binary).as_deref().ok() != Some(HOST) {
            write_atomic(&binary, HOST)?;
        }
        let mut child = Command::new(binary)
            .args([&std::process::id().to_string(), device])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        self.host = Some((device.into(), child, receive));
        Ok(())
    }
}
