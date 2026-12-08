use crate::{
    config::{CommandVariable, CompleteOn, Status, Task},
    desktop, tasks,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fs::File,
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    },
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

const MAX_FRAME: usize = 64 * 1024;
const MAX_BUTTONS: usize = 12;
const MAX_IMAGE: usize = 8 * 1024 * 1024;

enum Event {
    Started,
    Frame(Vec<u8>),
    Closed(Result<(), String>),
}

#[derive(Default)]
struct Process {
    cancelled: bool,
    child: Option<Child>,
}

struct Session {
    process: Arc<Mutex<Process>>,
    events: Receiver<Event>,
    outbound: SyncSender<Value>,
}

impl Session {
    fn spawn(
        task: Task,
        variables: Option<HashMap<String, CommandVariable>>,
        directory: PathBuf,
    ) -> Self {
        let process = Arc::new(Mutex::new(Process::default()));
        let worker = process.clone();
        let (send, events) = mpsc::sync_channel(32);
        let (outbound, incoming) = mpsc::sync_channel(32);
        thread::spawn(move || {
            let result = serve(
                &task,
                variables.as_ref(),
                &directory,
                &worker,
                &send,
                incoming,
            );
            let _ = send.send(Event::Closed(result.map_err(|err| err.to_string())));
        });
        Self {
            process,
            events,
            outbound,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut process = self.process.lock().unwrap();
        process.cancelled = true;
        if let Some(mut child) = process.child.take() {
            let _ = child.kill();
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

fn serve(
    task: &Task,
    variables: Option<&HashMap<String, CommandVariable>>,
    directory: &Path,
    process: &Mutex<Process>,
    events: &SyncSender<Event>,
    incoming: Receiver<Value>,
) -> io::Result<()> {
    let mut command = tasks::plugin_command(task, variables, directory)?;
    let (stdin, stdout) = {
        let mut process = process.lock().unwrap();
        if process.cancelled {
            return Ok(());
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pipes = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        process.child = Some(child);
        pipes
    };
    let mut stdin = io::BufWriter::new(stdin);
    thread::spawn(move || {
        for message in incoming {
            if serde_json::to_writer(&mut stdin, &message).is_err()
                || stdin.write_all(b"\n").and_then(|()| stdin.flush()).is_err()
            {
                break;
            }
        }
    });
    let _ = events.send(Event::Started);
    let mut stdout = BufReader::new(stdout);
    loop {
        let mut frame = Vec::new();
        if stdout
            .by_ref()
            .take(MAX_FRAME as u64 + 2)
            .read_until(b'\n', &mut frame)?
            == 0
        {
            break;
        }
        if frame.pop() != Some(b'\n') {
            return Err(io::Error::other("JSON-RPC 消息过长或缺少换行"));
        }
        if frame.last() == Some(&b'\r') {
            frame.pop();
        }
        if frame.len() > MAX_FRAME {
            return Err(io::Error::other("JSON-RPC 消息超过 64 KiB"));
        }
        if events.send(Event::Frame(frame)).is_err() {
            return Ok(());
        }
    }
    loop {
        {
            let mut process = process.lock().unwrap();
            let Some(child) = process.child.as_mut() else {
                return Ok(());
            };
            if let Some(status) = child.try_wait()? {
                process.child = None;
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "插件退出码 {}",
                        status.code().unwrap_or(-1)
                    )))
                };
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateChange {
    state: Status,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Raise {
    pub alarm_id: String,
    #[serde(default)]
    pub buttons: Vec<Button>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Clear {
    alarm_id: String,
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Button {
    pub id: String,
    pub label: String,
    action: Action,
}

#[derive(Clone, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Message {
        message: Value,
    },
    Http {
        url: String,
        #[serde(default)]
        mode: HttpMode,
        #[serde(default)]
        method: HttpMethod,
        #[serde(default, deserialize_with = "json_body")]
        body: Option<Value>,
    },
    Image {
        path: Option<PathBuf>,
        url: Option<String>,
    },
}

fn json_body<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(value).map(Some)
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum HttpMode {
    #[default]
    Direct,
    Browser,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
enum HttpMethod {
    #[default]
    Get,
    Post,
    Put,
    Patch,
    Delete,
    Head,
}

impl HttpMethod {
    fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
            Self::Head => "HEAD",
        }
    }
}

enum Call {
    State(Status),
    Raise(Raise),
    Clear(String),
}

type RpcError = (i32, &'static str);
const INVALID_REQUEST: RpcError = (-32600, "Invalid Request");
const INVALID_PARAMS: RpcError = (-32602, "Invalid params");

fn rpc_error(id: Value, (code, message): RpcError) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

fn parse_call(value: &Value) -> Result<(Option<&Value>, Result<Call, RpcError>), RpcError> {
    let object = value.as_object().ok_or(INVALID_REQUEST)?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object
            .keys()
            .any(|key| !matches!(key.as_str(), "jsonrpc" | "id" | "method" | "params"))
    {
        return Err(INVALID_REQUEST);
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .ok_or(INVALID_REQUEST)?;
    let id = object.get("id");
    if id.is_some_and(|id| !(id.is_string() || id.is_number() || id.is_null())) {
        return Err(INVALID_REQUEST);
    }
    let params = object.get("params").unwrap_or(&Value::Null);
    let call = match method {
        "task.state" => parameters::<StateChange>(params).map(|change| Call::State(change.state)),
        "alarm.raise" => parameters::<Raise>(params).and_then(|alarm| {
            alarm
                .valid()
                .then_some(Call::Raise(alarm))
                .ok_or(INVALID_PARAMS)
        }),
        "alarm.clear" => parameters::<Clear>(params).and_then(|clear| {
            valid_id(&clear.alarm_id)
                .then_some(Call::Clear(clear.alarm_id))
                .ok_or(INVALID_PARAMS)
        }),
        _ => Err((-32601, "Method not found")),
    };
    Ok((id, call))
}

fn parameters<T: DeserializeOwned>(value: &Value) -> Result<T, RpcError> {
    T::deserialize(value).map_err(|_| INVALID_PARAMS)
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

impl Raise {
    fn valid(&self) -> bool {
        let mut ids = HashSet::new();
        valid_id(&self.alarm_id)
            && self.buttons.len() <= MAX_BUTTONS
            && self.buttons.iter().all(|button| {
                valid_id(&button.id)
                    && ids.insert(&button.id)
                    && !button.label.trim().is_empty()
                    && button.label.chars().count() <= 40
                    && !button.label.chars().any(char::is_control)
                    && button.action.valid()
            })
    }
}

fn http_url(text: &str) -> Option<url::Url> {
    let url = url::Url::parse(text).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && !text.chars().any(char::is_control))
    .then_some(url)
}

impl Action {
    fn valid(&self) -> bool {
        match self {
            Self::Message { .. } => true,
            Self::Http {
                url,
                mode,
                method,
                body,
            } => {
                http_url(url).is_some()
                    && (*mode != HttpMode::Browser || *method == HttpMethod::Get)
                    && (!matches!(method, HttpMethod::Get | HttpMethod::Head) || body.is_none())
            }
            Self::Image {
                path: Some(path),
                url: None,
            } => !path.as_os_str().is_empty(),
            Self::Image {
                path: None,
                url: Some(url),
            } => http_url(url).is_some(),
            Self::Image { .. } => false,
        }
    }
}

pub struct ActiveAlarm {
    pub data: Raise,
    pub raised_at: Instant,
    pub image: Option<slint::Image>,
    pub feedback: String,
    action_result: Option<Receiver<Result<ActionResult, String>>>,
}

impl ActiveAlarm {
    pub fn busy(&self) -> bool {
        self.action_result.is_some()
    }

    fn poll_action(&mut self) -> bool {
        let Some(receiver) = &self.action_result else {
            return false;
        };
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err("操作已中断".into()),
        };
        self.action_result = None;
        match outcome {
            Ok(ActionResult::Image(data)) => {
                self.image = Some(slint::Image::from_rgba8(
                    slint::SharedPixelBuffer::clone_from_slice(
                        &data.pixels,
                        data.width,
                        data.height,
                    ),
                ));
            }
            Ok(ActionResult::Http(code)) => self.feedback = format!("HTTP {code}"),
            Ok(ActionResult::Browser) => {}
            Err(error) => self.feedback = format!("操作失败：{error}"),
        }
        true
    }
}

pub struct Run {
    pub task: Task,
    pub state: Status,
    pub alarm: Option<ActiveAlarm>,
    pub error: Option<String>,
    session: Option<Session>,
    explicit_state: bool,
}

impl Run {
    pub fn start(
        task: Task,
        variables: Option<HashMap<String, CommandVariable>>,
        directory: PathBuf,
    ) -> Self {
        let session = Session::spawn(task.clone(), variables, directory);
        Self {
            task,
            state: Status::Working,
            alarm: None,
            error: None,
            session: Some(session),
            explicit_state: false,
        }
    }

    pub fn running(&self) -> bool {
        self.session.is_some()
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = self.alarm.as_mut().is_some_and(ActiveAlarm::poll_action);
        for _ in 0..32 {
            let Some(session) = &self.session else { break };
            let event = match session.events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => Event::Closed(Err("插件连接已中断".into())),
            };
            match event {
                Event::Started if self.task.complete_on == CompleteOn::Start => {
                    self.state = Status::Done;
                    changed = true;
                }
                Event::Started => {}
                Event::Frame(frame) => {
                    let outbound = session.outbound.clone();
                    let response = match serde_json::from_slice::<Value>(&frame) {
                        Ok(value) => self.call(value, &mut changed),
                        Err(_) => Some(rpc_error(Value::Null, (-32700, "Parse error"))),
                    };
                    if let Some(response) = response
                        && matches!(
                            outbound.try_send(response),
                            Err(mpsc::TrySendError::Full(_))
                        )
                    {
                        self.close(Err("插件没有及时读取 JSON-RPC 回包".into()));
                        return true;
                    }
                }
                Event::Closed(outcome) => {
                    self.close(outcome);
                    return true;
                }
            }
        }
        changed
    }

    fn close(&mut self, outcome: Result<(), String>) {
        self.session = None;
        self.alarm = None;
        if let Err(err) = outcome {
            self.state = Status::Failed;
            self.error = Some(err);
        } else if !self.explicit_state {
            self.state = Status::Done;
        }
    }

    fn call(&mut self, value: Value, changed: &mut bool) -> Option<Value> {
        if let Value::Array(calls) = value {
            if calls.is_empty() {
                return Some(rpc_error(Value::Null, INVALID_REQUEST));
            }
            let responses: Vec<_> = calls
                .into_iter()
                .filter_map(|call| self.single_call(&call, changed))
                .collect();
            return (!responses.is_empty()).then_some(Value::Array(responses));
        }
        self.single_call(&value, changed)
    }

    fn single_call(&mut self, value: &Value, changed: &mut bool) -> Option<Value> {
        match parse_call(value) {
            Ok((id, Ok(call))) => {
                *changed |= self.apply(call);
                id.map(|id| json!({"jsonrpc":"2.0", "id":id, "result":null}))
            }
            Ok((id, Err(error))) => id.map(|id| rpc_error(id.clone(), error)),
            Err(error) => Some(rpc_error(Value::Null, error)),
        }
    }

    fn apply(&mut self, call: Call) -> bool {
        match call {
            Call::State(state) => {
                self.explicit_state = true;
                let changed = self.state != state;
                self.state = state;
                changed
            }
            Call::Raise(data) => {
                let mut raised_at = Instant::now();
                if let Some(active) = &self.alarm {
                    if active.data == data {
                        return false;
                    }
                    if active.data.alarm_id == data.alarm_id {
                        raised_at = active.raised_at;
                    }
                }
                self.alarm = Some(ActiveAlarm {
                    data,
                    raised_at,
                    image: None,
                    feedback: String::new(),
                    action_result: None,
                });
                true
            }
            Call::Clear(id) => {
                if self
                    .alarm
                    .as_ref()
                    .is_some_and(|alarm| alarm.data.alarm_id == id)
                {
                    self.alarm = None;
                    return true;
                }
                false
            }
        }
    }

    pub fn click(&mut self, alarm_id: &str, button_id: &str, directory: &Path) {
        let (Some(session), Some(alarm)) = (&self.session, &mut self.alarm) else {
            return;
        };
        if alarm.data.alarm_id != alarm_id || alarm.busy() {
            return;
        }
        let Some(button) = alarm
            .data
            .buttons
            .iter()
            .find(|button| button.id == button_id)
        else {
            return;
        };
        alarm.feedback.clear();
        if let Action::Message { message } = &button.action {
            let notification = json!({
                "jsonrpc":"2.0", "method":"alarm.action",
                "params":{"alarm_id":alarm_id, "button_id":button_id, "message":message}
            });
            if session.outbound.try_send(notification).is_err() {
                alarm.feedback = "无法向插件发送消息".into();
            }
        } else {
            let action = button.action.clone();
            let cwd = tasks::working_directory(self.task.cwd.as_deref(), directory);
            let (send, receive) = mpsc::sync_channel(1);
            alarm.action_result = Some(receive);
            thread::spawn(move || {
                let _ = send.send(run_action(action, &cwd).map_err(|err| err.to_string()));
            });
        }
    }
}

struct ImageData {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

enum ActionResult {
    Http(u16),
    Browser,
    Image(ImageData),
}

fn run_action(action: Action, cwd: &Path) -> Result<ActionResult, Box<dyn Error>> {
    match action {
        Action::Http {
            url,
            mode: HttpMode::Browser,
            ..
        } => {
            let url = desktop::wide(http_url(&url).ok_or("HTTP 地址无效")?.as_str());
            let result = unsafe {
                let com = CoInitializeEx(
                    null(),
                    (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
                );
                let result = ShellExecuteW(
                    null_mut(),
                    null(),
                    url.as_ptr(),
                    null(),
                    null(),
                    SW_SHOWNORMAL,
                );
                if com >= 0 {
                    CoUninitialize();
                }
                result
            };
            if result as isize <= 32 {
                return Err(format!("无法打开浏览器（{}）", result as isize).into());
            }
            Ok(ActionResult::Browser)
        }
        Action::Http {
            url, method, body, ..
        } => {
            let response = request(&url, method, body)?;
            Ok(ActionResult::Http(response.status().as_u16()))
        }
        Action::Image { path, url } => {
            let mut bytes = Vec::new();
            let limit = MAX_IMAGE as u64 + 1;
            if let Some(path) = path {
                File::open(cwd.join(path))?
                    .take(limit)
                    .read_to_end(&mut bytes)?;
            } else if let Some(url) = url {
                request(&url, HttpMethod::Get, None)?
                    .into_body()
                    .into_reader()
                    .take(limit)
                    .read_to_end(&mut bytes)?;
            }
            if bytes.len() > MAX_IMAGE {
                return Err("图片超过 8 MiB".into());
            }
            let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(4096);
            limits.max_image_height = Some(4096);
            limits.max_alloc = Some(96 * 1024 * 1024);
            reader.limits(limits);
            let image = reader.decode()?;
            let image = if image.width() > 1000 || image.height() > 600 {
                image.thumbnail(1000, 600)
            } else {
                image
            }
            .into_rgba8();
            let (width, height) = image.dimensions();
            Ok(ActionResult::Image(ImageData {
                width,
                height,
                pixels: image.into_raw(),
            }))
        }
        Action::Message { .. } => unreachable!(),
    }
}

fn request(
    url: &str,
    method: HttpMethod,
    body: Option<Value>,
) -> Result<ureq::http::Response<ureq::Body>, Box<dyn Error>> {
    let url = http_url(url).ok_or("HTTP 地址无效")?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .build()
        .into();
    let request = ureq::http::Request::builder()
        .method(method.name())
        .uri(url.as_str());
    let response = if let Some(body) = body {
        agent.run(
            request
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&body)?)?,
        )?
    } else {
        agent.run(request.body(())?)?
    };
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(format!("HTTP {}", response.status().as_u16()).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn alert_validation_rejects_targets_and_invalid_buttons() {
        for params in [
            json!({"alarm_id":"a","label_id":"somewhere-else"}),
            json!({"alarm_id":"a","task_id":"sibling"}),
            json!({"alarm_id":"a","buttons":[{"id":"1","label":"Open","action":{"type":"http","mode":"browser","url":"file:///secret"}}]}),
            json!({"alarm_id":"a","buttons":[{"id":"1","label":"Open","action":{"type":"http","mode":"browser","method":"POST","url":"https://example.com"}}]}),
            json!({"alarm_id":"a","buttons":[{"id":"1","label":"Open","action":{"type":"image","path":"a.png","url":"https://example.com/b.png"}}]}),
            json!({"alarm_id":"a","buttons":[
                {"id":"1","label":"One","action":{"type":"message","message":1}},
                {"id":"1","label":"Two","action":{"type":"message","message":2}}
            ]}),
        ] {
            let request = json!({"jsonrpc":"2.0","id":1,"method":"alarm.raise","params":params});
            assert!(matches!(parse_call(&request), Ok((_, Err(INVALID_PARAMS)))));
        }
    }

    #[test]
    fn real_stdio_connections_keep_alarm_and_button_messages_scoped() {
        let directory = tempfile::tempdir().unwrap();
        let task: Task = serde_json::from_value(json!({
            "id":"monitor", "title":"Monitor", "plugin":{}, "program":"powershell.exe",
            "args":["-NoProfile","-NonInteractive","-Command",r#"
                $ErrorActionPreference = 'Stop'
                [Console]::WriteLine('{"jsonrpc":"2.0","id":8,"method":"task.state","params":{"state":"failed","task_id":"other"}}')
                $reject = [Console]::ReadLine() | ConvertFrom-Json
                if ($reject.id -ne 8 -or $reject.error.code -ne -32602) { exit 21 }
                [Console]::WriteLine('[{"jsonrpc":"2.0","method":"task.state","params":{"state":"pending"}},{"jsonrpc":"2.0","method":"alarm.raise","params":{"alarm_id":"shared","buttons":[{"id":"ack","label":"Confirm","action":{"type":"message","message":{"command":"ack"}}}]}}]')
                $action = [Console]::ReadLine() | ConvertFrom-Json
                if ($action.method -ne 'alarm.action' -or $action.params.alarm_id -ne 'shared' -or $action.params.button_id -ne 'ack' -or $action.params.message.command -ne 'ack') { exit 22 }
                [Console]::WriteLine('{"jsonrpc":"2.0","method":"alarm.clear","params":{"alarm_id":"old"}}')
                [Console]::WriteLine('{"jsonrpc":"2.0","id":9,"method":"alarm.raise","params":{"alarm_id":"shared","buttons":[]}}')
                $accept = [Console]::ReadLine() | ConvertFrom-Json
                if ($accept.id -ne 9 -or $accept.PSObject.Properties.Name -notcontains 'result') { exit 23 }
                [Console]::WriteLine('{"jsonrpc":"2.0","method":"alarm.clear","params":{"alarm_id":"shared"}}')
                [Console]::WriteLine('{"jsonrpc":"2.0","method":"task.state","params":{"state":"done"}}')
            "#]
        })).unwrap();
        let mut first = Run::start(task.clone(), None, directory.path().into());
        let mut second = Run::start(task, None, directory.path().into());
        pump_until(&mut first, |run| run.alarm.is_some());
        pump_until(&mut second, |run| run.alarm.is_some());
        assert!(first.state == Status::Pending && second.state == Status::Pending);
        assert_eq!(first.alarm.as_ref().unwrap().data.alarm_id, "shared");

        first.click("old", "ack", directory.path());
        first.click("shared", "missing", directory.path());
        first.click("shared", "ack", directory.path());
        pump_until(&mut first, |run| !run.running());
        assert!(first.error.is_none(), "{:?}", first.error);
        assert!(first.state == Status::Done && first.alarm.is_none());
        second.poll();
        assert!(second.running() && second.state == Status::Pending && second.alarm.is_some());
    }

    fn pump_until(run: &mut Run, ready: impl Fn(&Run) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready(run) {
            run.poll();
            assert!(
                Instant::now() < deadline,
                "plugin did not reach expected state: {:?}",
                run.error
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn replacement_and_clear_are_matched_to_the_current_alarm() {
        let task =
            serde_json::from_value(json!({"id":"x","title":"X","program":"cmd.exe","plugin":{}}))
                .unwrap();
        let mut run = Run {
            task,
            state: Status::Working,
            alarm: None,
            error: None,
            session: None,
            explicit_state: false,
        };
        let raise = |alarm_id: &str| {
            Call::Raise(Raise {
                alarm_id: alarm_id.into(),
                buttons: Vec::new(),
            })
        };
        run.apply(raise("same"));
        let time = run.alarm.as_ref().unwrap().raised_at;
        assert!(!run.apply(raise("same")));
        let update = parameters::<Raise>(&json!({"alarm_id":"same","buttons":[
            {"id":"1","label":"OK","action":{"type":"message","message":true}}
        ]}))
        .unwrap_or_else(|_| panic!("invalid fixture"));
        assert!(run.apply(Call::Raise(update)));
        assert_eq!(run.alarm.as_ref().unwrap().raised_at, time);
        assert!(run.apply(raise("other")));
        assert!(!run.apply(Call::Clear("same".into())));
        assert!(run.apply(Call::Clear("other".into())));
        assert!(run.alarm.is_none());
    }

    #[test]
    fn direct_http_sends_the_requested_method_and_json() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!("http://{}/job", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut connection = loop {
                match listener.accept() {
                    Ok((connection, _)) => break connection,
                    Err(err)
                        if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("HTTP client did not connect: {err}"),
                }
            };
            connection
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = BufReader::new(&mut connection);
            let mut line = String::new();
            request.read_line(&mut line).unwrap();
            assert_eq!(line, "POST /job HTTP/1.1\r\n");
            let mut content_length = 0;
            loop {
                line.clear();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; content_length];
            request.read_exact(&mut body).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                json!({"state":"stop"})
            );
            connection
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let result = run_action(
            Action::Http {
                url: address,
                mode: HttpMode::Direct,
                method: HttpMethod::Post,
                body: Some(json!({"state":"stop"})),
            },
            Path::new("."),
        );
        server.join().unwrap();
        assert!(matches!(result, Ok(ActionResult::Http(204))));
    }

    #[test]
    fn an_image_button_loads_a_relative_raster_from_the_plugin_directory() {
        let directory = tempfile::tempdir().unwrap();
        image::RgbaImage::from_pixel(2, 3, image::Rgba([218, 50, 40, 255]))
            .save(directory.path().join("preview.png"))
            .unwrap();
        let result = run_action(
            Action::Image {
                path: Some("preview.png".into()),
                url: None,
            },
            directory.path(),
        )
        .unwrap();
        let ActionResult::Image(preview) = result else {
            panic!("expected an image")
        };
        assert_eq!((preview.width, preview.height), (2, 3));
        assert_eq!(&preview.pixels[..4], &[218, 50, 40, 255]);
    }
}
