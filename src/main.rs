#![windows_subsystem = "windows"]

mod config;
mod desktop;
mod engine;
mod tasks;

use config::{Config, Preferences, Status, Task};
use desktop::{Bar, ClickAway};
use engine::Engine;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use std::{
    cell::RefCell, collections::HashMap, env, fs, io, path::PathBuf, process::Command,
    ptr::null_mut, time::Duration,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND},
    System::Threading::CreateMutexW,
    UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
};

slint::include_modules!();

type TaskKey = (String, String);
enum TaskState {
    Running,
    Finished(tasks::ResultView),
}

struct App {
    sidebar: Sidebar,
    panel: Panel,
    directory: PathBuf,
    config: Config,
    prefs: Preferences,
    results: HashMap<TaskKey, (Task, TaskState)>,
    selected: Option<String>,
    shown_result: Option<TaskKey>,
    panel_anchor: Option<f32>,
    panel_open: bool,
    panel_handle: HWND,
    click_away: Option<ClickAway>,
    bar: Option<Bar>,
    engine: Engine,
}

impl App {
    fn dismiss_outside_click(&mut self) {
        if self
            .click_away
            .as_ref()
            .is_some_and(ClickAway::take_dismissal)
        {
            self.close_panel();
        }
    }

    fn tick(&mut self) {
        self.dismiss_outside_click();
        let panel_height = if self.panel.get_settings() {
            358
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
        };
        if self.bar.is_none() {
            self.bar = desktop::hwnd(self.sidebar.window()).map(Bar::new);
        }
        let Some(bar) = &mut self.bar else { return };
        if self.panel_open
            && self.panel_handle.is_null()
            && let Some(handle) = desktop::hwnd(self.panel.window())
        {
            self.panel_handle = handle;
            desktop::tool_window(handle, bar.handle());
            self.click_away = Some(ClickAway::watch(bar.handle(), handle));
        }
        let panel = (self.panel_open && !self.panel_handle.is_null()).then_some(self.panel_handle);
        let auto_hide = self.prefs.auto_hide;
        let hidden = match bar.update(auto_hide, panel) {
            Ok(hidden) => hidden,
            Err(err) => {
                self.panel
                    .set_desktop_hint(format!("侧栏定位失败：{err}").into());
                return;
            }
        };
        if let Some(handle) = panel.filter(|_| !hidden) {
            let _ = bar.position_panel(handle, self.panel_anchor, panel_height);
        }
        self.panel.set_desktop_hint(
            self.engine
                .update(&self.directory, bar.device(), !auto_hide)
                .into(),
        );
        if hidden && self.panel_open {
            self.close_panel();
        }
    }

    fn open_label(&mut self, index: i32, anchor: f32) {
        self.dismiss_outside_click();
        let Some(label) = self.config.labels.get(index as usize) else {
            return;
        };
        if self.panel_open && self.selected.as_ref() == Some(&label.id) {
            self.close_panel();
            return;
        }
        self.selected = Some(label.id.clone());
        self.shown_result = None;
        self.panel.set_settings(false);
        self.refresh();
        self.open_panel(Some(anchor));
    }

    fn open_settings(&mut self) {
        self.dismiss_outside_click();
        if self.panel_open && self.panel.get_settings() {
            self.close_panel();
            return;
        }
        self.selected = None;
        self.shown_result = None;
        self.panel.set_settings(true);
        self.refresh();
        self.open_panel(None);
    }

    fn open_panel(&mut self, anchor: Option<f32>) {
        self.panel_anchor = anchor;
        if !self.panel_open {
            self.panel_open = self.panel.show().is_ok();
        }
        if self.panel_open {
            self.tick();
        }
    }

    fn close_panel(&mut self) {
        if !self.panel_open {
            return;
        }
        self.click_away.take();
        let _ = self.panel.hide();
        self.panel_open = false;
        // Slint may recreate the native window when it is shown again.
        self.panel_handle = null_mut();
        self.selected = None;
        self.shown_result = None;
        self.refresh();
    }

    fn refresh(&self) {
        let rows = self
            .config
            .labels
            .iter()
            .map(|label| {
                let status = self.status(&label.id, label.status);
                LabelRow {
                    title: label.title.as_str().into(),
                    status: status.name().into(),
                    tone: status.color(),
                }
            })
            .collect::<Vec<_>>();
        self.sidebar.set_labels(model(rows));
        self.sidebar.set_auto_hide(self.prefs.auto_hide);
        self.panel.set_auto_hide(self.prefs.auto_hide);
        let selected = self
            .config
            .labels
            .iter()
            .enumerate()
            .find(|(_, label)| self.selected.as_ref() == Some(&label.id));
        let Some((index, label)) = selected else {
            self.sidebar.set_selected(-1);
            self.panel.set_tasks(model(Vec::new()));
            self.panel.set_output("".into());
            return;
        };
        self.sidebar.set_selected(index as i32);
        let status = self.status(&label.id, label.status);
        self.panel.set_heading(label.title.as_str().into());
        self.panel
            .set_description(label.description.as_str().into());
        self.panel
            .set_status_index(Status::ALL.iter().position(|item| *item == status).unwrap() as i32);
        self.panel.set_running(self.running(&label.id));
        let rows = label
            .tasks
            .iter()
            .map(|task| {
                let key = (label.id.clone(), task.id.clone());
                let state = self.results.get(&key).map(|(_, state)| state);
                let (running, has_result, status, tone) = match state {
                    Some(TaskState::Running) => (true, false, "", Status::Working.color()),
                    Some(TaskState::Finished(result)) if result.ok => {
                        (false, true, "完成", Status::Done.color())
                    }
                    Some(TaskState::Finished(_)) => (false, true, "失败", Status::Failed.color()),
                    None => (false, false, "", slint::Color::from_rgb_u8(80, 70, 48)),
                };
                let mut hint = task.program.clone();
                for arg in &task.args {
                    hint.push(' ');
                    hint.push_str(&format!("{arg:?}"));
                }
                let mut title = task.title.clone();
                if task.fit_work_area {
                    if let Ok(area) = desktop::work_area() {
                        let width = area.right - area.left;
                        let height = area.bottom - area.top;
                        title = format!("{width} × {height}");
                    }
                    if let Some(address) = task.remote_desktop_address() {
                        hint = format!("{address} · 使用 Windows 保存的凭据");
                    }
                }
                TaskRow {
                    title: title.into(),
                    state: status.into(),
                    tone,
                    running,
                    hint: hint.into(),
                    has_result,
                }
            })
            .collect();
        self.panel.set_tasks(model(rows));
        let output = self
            .shown_result
            .as_ref()
            .and_then(|key| match self.results.get(key) {
                Some((_, TaskState::Finished(result))) => Some(result.text.as_str()),
                _ => None,
            });
        self.panel.set_output(output.unwrap_or_default().into());
    }

    fn running(&self, label_id: &str) -> bool {
        self.results
            .iter()
            .any(|((id, _), (_, state))| id == label_id && matches!(state, TaskState::Running))
    }

    fn status(&self, label_id: &str, initial: Status) -> Status {
        if self.running(label_id) {
            Status::Working
        } else {
            self.prefs
                .statuses
                .get(label_id)
                .copied()
                .unwrap_or(initial)
        }
    }

    fn save_preferences(&self) {
        let result = serde_json::to_vec_pretty(&self.prefs)
            .map_err(io::Error::other)
            .and_then(|bytes| {
                config::write_atomic(&self.directory.join("preferences.json"), &bytes)
            });
        if let Err(err) = result {
            self.panel.set_notice(format!("设置保存失败：{err}").into());
        }
    }

    fn task(&self, index: i32) -> Option<(TaskKey, Task)> {
        let id = self.selected.as_ref()?;
        let label = self.config.labels.iter().find(|label| &label.id == id)?;
        let task = label.tasks.get(index as usize)?.clone();
        Some(((id.clone(), task.id.clone()), task))
    }

    fn run_task(&mut self, index: i32) {
        let Some((key, task)) = self.task(index) else {
            return;
        };
        if matches!(self.results.get(&key), Some((_, TaskState::Running))) {
            return;
        }
        self.results
            .insert(key.clone(), (task.clone(), TaskState::Running));
        self.shown_result = Some(key.clone());
        if task.fit_work_area {
            self.close_panel();
        } else {
            self.refresh();
        }
        let directory = self.directory.clone();
        std::thread::spawn(move || {
            let outcome = tasks::execute(&task, &directory);
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|app| app.finish_task(key, task, outcome))
            });
        });
    }

    fn finish_task(&mut self, key: TaskKey, task: Task, outcome: tasks::ResultView) {
        let (label_id, _) = &key;
        let valid = self
            .config
            .labels
            .iter()
            .any(|label| &label.id == label_id && label.tasks.contains(&task));
        if valid {
            self.results
                .insert(key.clone(), (task, TaskState::Finished(outcome)));
            let failure = self.results.iter().any(|((id, _), (_, state))| {
                id == label_id && matches!(state, TaskState::Finished(result) if !result.ok)
            });
            self.prefs.statuses.insert(
                label_id.clone(),
                if failure {
                    Status::Failed
                } else {
                    Status::Done
                },
            );
            self.save_preferences();
        } else {
            self.results.remove(&key);
        }
        self.refresh();
    }

    fn reload(&mut self) {
        match Config::load(&self.directory.join("labels.json")) {
            Ok(config) => {
                self.results.retain(|(id, _), (task, state)| {
                    matches!(state, TaskState::Running)
                        || config
                            .labels
                            .iter()
                            .any(|label| &label.id == id && label.tasks.contains(task))
                });
                self.config = config;
                self.panel.set_notice("配置已读取".into());
                self.refresh();
            }
            Err(err) => self.panel.set_notice(format!("配置读取失败：{err}").into()),
        }
    }
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(rows))
}

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

fn with_app(action: impl FnOnce(&mut App)) {
    APP.with_borrow_mut(|app| {
        if let Some(app) = app {
            action(app);
        }
    });
}

fn toggle_mode() {
    with_app(|app| {
        app.prefs.auto_hide = !app.prefs.auto_hide;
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
        Err(err) => (
            Config { labels: Vec::new() },
            format!("配置读取失败：{err}"),
        ),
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
        .select()?;
    let sidebar = Sidebar::new()?;
    let panel = Panel::new()?;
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
    sidebar.on_open_label(|index, anchor| with_app(|app| app.open_label(index, anchor)));
    sidebar.on_open_settings(|| with_app(App::open_settings));
    sidebar.on_dismiss_panel(|| with_app(App::close_panel));
    sidebar.on_toggle_mode(|| {
        with_app(App::close_panel);
        toggle_mode();
    });
    sidebar.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::KeepWindowShown
    });
    panel.on_toggle_mode(toggle_mode);
    panel.on_dismiss(|| with_app(App::close_panel));
    panel.window().on_close_requested(|| {
        with_app(App::close_panel);
        slint::CloseRequestResponse::KeepWindowShown
    });
    panel.on_quit(|| {
        let _ = slint::quit_event_loop();
    });
    panel.on_choose_status(|index| {
        with_app(|app| {
            if let Some(id) = app.selected.clone()
                && !app.running(&id)
                && let Some(status) = Status::ALL.get(index as usize)
            {
                app.prefs.statuses.insert(id, *status);
                app.save_preferences();
                app.refresh();
            }
        })
    });
    panel.on_run_task(|index| with_app(|app| app.run_task(index)));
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
    panel.on_edit_config(|| {
        with_app(|app| {
            if let Err(err) = Command::new("notepad.exe")
                .arg(app.directory.join("labels.json"))
                .spawn()
            {
                app.panel.set_notice(format!("无法打开配置：{err}").into());
            }
        })
    });
    panel.on_reload_config(|| with_app(App::reload));
    sidebar.show()?;
    let app = App {
        sidebar,
        panel,
        directory,
        config,
        prefs,
        results: HashMap::new(),
        selected: None,
        shown_result: None,
        panel_anchor: None,
        panel_open: false,
        panel_handle: null_mut(),
        click_away: None,
        bar: None,
        engine: Engine::new(),
    };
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
        app.bar.take();
    });
    APP.set(None);
    result?;
    Ok(())
}
