use crate::{
    TaskKey,
    config::{AlarmOptions, Config, Preferences},
};
use rhai::{Engine, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Read},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

const MAX_IN_FLIGHT: usize = 6;
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_RULE: usize = 8192;

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    #[default]
    Get,
    Post,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HttpMonitor {
    pub enabled: bool,
    pub url: String,
    pub method: Method,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    pub interval_secs: u32,
    pub timeout_secs: u32,
    pub failure_threshold: u32,
    pub rhai: String,
}

impl Default for HttpMonitor {
    fn default() -> Self {
        Self {
            enabled: true,
            url: String::new(),
            method: Method::Get,
            params: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: None,
            interval_secs: 30,
            timeout_secs: 10,
            failure_threshold: 3,
            rhai: "json.alarm == true".into(),
        }
    }
}

fn engine() -> Engine {
    let mut engine = Engine::new();
    engine
        .disable_symbol("eval")
        .disable_symbol("print")
        .disable_symbol("debug")
        .set_fail_on_invalid_map_property(true)
        .set_max_operations(25_000)
        .set_max_call_levels(16)
        .set_max_expr_depths(48, 32)
        .set_max_functions(16)
        .set_max_variables(128)
        .set_max_string_size(MAX_RESPONSE)
        .set_max_map_size(4096)
        .set_max_array_size(16384);
    engine
}

fn compile(engine: &Engine, rule: &str) -> io::Result<(rhai::AST, bool)> {
    if rule.trim().is_empty() || rule.len() > MAX_RULE {
        return Err(io::Error::other("请填写 Rhai 规则，最多 8 KiB"));
    }
    let ast = engine
        .compile(rule)
        .map_err(|err| io::Error::other(format!("Rhai 语法错误 · {}", err.position())))?;
    let function = ast
        .iter_functions()
        .any(|f| f.name == "alarm" && f.params.len() == 1);
    if !function && ast.iter_functions().next().is_some() {
        return Err(io::Error::other("请定义 fn alarm(json) 或使用布尔表达式"));
    }
    Ok((ast, function))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    Connection,
    Http(u16),
    Response,
    Rule,
}

impl Failure {
    fn label(self) -> String {
        match self {
            Self::Connection => "连接失败或超时".into(),
            Self::Http(code) => format!("HTTP {code}"),
            Self::Response => "无效或过大的 JSON".into(),
            Self::Rule => "Rhai 判定失败".into(),
        }
    }
}

impl HttpMonitor {
    pub fn validate(&self) -> io::Result<()> {
        if !(1..=86400).contains(&self.interval_secs) {
            return Err(io::Error::other("轮询间隔需为 1–86400 秒"));
        }
        if !(1..=300).contains(&self.timeout_secs) {
            return Err(io::Error::other("超时需为 1–300 秒"));
        }
        if !(1..=1000).contains(&self.failure_threshold) {
            return Err(io::Error::other("连续失败需为 1–1000 次"));
        }
        self.request()?;
        compile(&engine(), &self.rhai)?;
        Ok(())
    }

    fn request(&self) -> io::Result<ureq::http::Request<Vec<u8>>> {
        let mut url = crate::plugin::http_url(&self.url)
            .filter(|url| url.fragment().is_none())
            .ok_or_else(|| io::Error::other("请填写有效的 HTTP 或 HTTPS 地址"))?;
        for (name, value) in &self.params {
            if name.trim().is_empty()
                || !matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
            {
                return Err(io::Error::other("查询参数值应为字符串、数字或布尔值"));
            }
            let value = match value {
                Value::String(text) => text.clone(),
                _ => value.to_string(),
            };
            url.query_pairs_mut().append_pair(name, &value);
        }
        let method = match self.method {
            Method::Get if self.body.is_some() => {
                return Err(io::Error::other("GET 请使用查询参数"));
            }
            Method::Get => "GET",
            Method::Post => "POST",
        };
        let mut builder = ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str());
        for (name, value) in &self.headers {
            if matches!(
                name.to_ascii_lowercase().as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "upgrade"
                    | "proxy-authorization"
            ) {
                return Err(io::Error::other("请求头包含保留字段"));
            }
            builder = builder.header(name, value);
        }
        let body = if let Some(value) = &self.body {
            if !self
                .headers
                .keys()
                .any(|key| key.eq_ignore_ascii_case("content-type"))
            {
                builder = builder.header("Content-Type", "application/json");
            }
            serde_json::to_vec(value)?
        } else {
            Vec::new()
        };
        builder
            .body(body)
            .map_err(|_| io::Error::other("请检查接口地址及请求头"))
    }

    fn evaluate(&self, json: Value) -> Result<bool, Failure> {
        let engine = engine();
        let (ast, function) = compile(&engine, &self.rhai).map_err(|_| Failure::Rule)?;
        // The response is data, never script source.
        let data = rhai::serde::to_dynamic(json).map_err(|_| Failure::Response)?;
        let mut scope = Scope::new();
        if function {
            engine.call_fn::<bool>(&mut scope, &ast, "alarm", (data,))
        } else {
            scope.push_constant_dynamic("json", data);
            engine.eval_ast_with_scope::<bool>(&mut scope, &ast)
        }
        .map_err(|_| Failure::Rule)
    }

    fn check(&self, agent: &ureq::Agent) -> Result<bool, Failure> {
        let req = self.request().map_err(|_| Failure::Connection)?;
        let response = agent.run(req).map_err(|_| Failure::Connection)?;
        if !response.status().is_success() {
            return Err(Failure::Http(response.status().as_u16()));
        }
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_RESPONSE as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Failure::Connection)?;
        if bytes.len() > MAX_RESPONSE {
            return Err(Failure::Response);
        }
        self.evaluate(serde_json::from_slice(&bytes).map_err(|_| Failure::Response)?)
    }
}

struct Poll {
    spec: Arc<HttpMonitor>,
    agent: ureq::Agent,
    next: Instant,
    running: bool,
    failures: u32,
    failure: Option<Failure>,
    raised: Option<Instant>,
}

impl Poll {
    fn new(spec: &HttpMonitor, now: Instant) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(spec.timeout_secs.into())))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Self {
            spec: Arc::new(spec.clone()),
            agent,
            next: now,
            running: false,
            failures: 0,
            failure: None,
            raised: None,
        }
    }

    fn receive(&mut self, result: Result<bool, Failure>, now: Instant) -> bool {
        let previous = (self.raised, self.failure, self.failures);
        self.running = false;
        match result {
            Ok(triggered) => {
                self.failures = 0;
                self.failure = None;
                if triggered {
                    self.raised.get_or_insert(now);
                } else {
                    self.raised = None;
                }
            }
            Err(reason) => {
                self.failures = (self.failures + 1).min(self.spec.failure_threshold);
                self.failure = Some(reason);
                if self.failures >= self.spec.failure_threshold {
                    self.raised.get_or_insert(now);
                }
            }
        }
        previous != (self.raised, self.failure, self.failures)
    }
}

struct Watch {
    options: AlarmOptions,
    deadline: Option<(i64, Instant)>,
    poll: Option<Poll>,
}

impl Watch {
    fn raised(&self) -> Option<Instant> {
        self.deadline
            .map(|(_, start)| start)
            .max(self.poll.as_ref().and_then(|p| p.raised))
    }

    fn message(&self) -> String {
        let mut reasons = Vec::new();
        if self.deadline.is_some() {
            reasons.push("到期未完成".to_string());
        }
        if let Some(poll) = &self.poll {
            if let Some(error) = poll.failure {
                if poll.raised.is_some() && poll.failures < poll.spec.failure_threshold {
                    reasons.push("待恢复".into());
                }
                reasons.push(format!(
                    "{} {}/{}",
                    error.label(),
                    poll.failures,
                    poll.spec.failure_threshold
                ));
            } else if poll.raised.is_some() {
                reasons.push("接口返回报警".to_string());
            }
        }
        reasons.join(" · ")
    }
}

struct Flight {
    key: TaskKey,
    spec: Arc<HttpMonitor>,
    result: mpsc::Receiver<Result<bool, Failure>>,
}

#[derive(Default)]
pub struct Monitors {
    watches: HashMap<TaskKey, Watch>,
    flights: Vec<Flight>,
}

impl Monitors {
    pub fn sync(&mut self, config: &Config, prefs: &Preferences, now: Instant) {
        let mut watches = HashMap::new();
        for label in &config.labels {
            if prefs.labels.trash.contains(&label.id) {
                continue;
            }
            for task in &label.tasks {
                let overdue = prefs.overdue_since(&label.id, &task.id);
                let monitor = task.http_monitor.as_ref().filter(|spec| spec.enabled);
                if overdue.is_none() && monitor.is_none() {
                    continue;
                }
                let key = (label.id.clone(), task.id.clone());
                let old = self.watches.remove(&key);
                let deadline = overdue.map(|boundary| {
                    old.as_ref()
                        .and_then(|watch| watch.deadline)
                        .filter(|(previous, _)| *previous == boundary)
                        .unwrap_or((boundary, now))
                });
                let poll = monitor.map(|spec| {
                    old.and_then(|watch| watch.poll)
                        .filter(|poll| *poll.spec == *spec)
                        .unwrap_or_else(|| Poll::new(spec, now))
                });
                watches.insert(
                    key,
                    Watch {
                        options: task.alarm_options(),
                        deadline,
                        poll,
                    },
                );
            }
        }
        self.watches = watches;
    }

    pub fn task(&self, key: &TaskKey) -> (bool, String) {
        self.watches
            .get(key)
            .map(|w| (w.raised().is_some(), w.message()))
            .unwrap_or_default()
    }

    pub fn active(&self) -> impl Iterator<Item = (&str, AlarmOptions, Instant)> {
        self.watches.iter().filter_map(|((label, _), watch)| {
            Some((label.as_str(), watch.options, watch.raised()?))
        })
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        self.flights.retain(|flight| {
            let result = match flight.result.try_recv() {
                Ok(value) => value,
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => Err(Failure::Connection),
            };
            // Ignore a late reply from a deleted, disabled or reconfigured monitor.
            if let Some(poll) = self
                .watches
                .get_mut(&flight.key)
                .and_then(|w| w.poll.as_mut())
                && Arc::ptr_eq(&flight.spec, &poll.spec)
            {
                changed |= poll.receive(result, now);
            }
            false
        });
        let mut due = self
            .watches
            .iter_mut()
            .filter_map(|(key, watch)| {
                let poll = watch.poll.as_mut()?;
                (!poll.running && poll.next <= now).then_some((key, poll))
            })
            .collect::<Vec<_>>();
        due.sort_unstable_by_key(|(_, poll)| poll.next);
        for (key, poll) in due.into_iter().take(MAX_IN_FLIGHT - self.flights.len()) {
            let spec = poll.spec.clone();
            let agent = poll.agent.clone();
            let (tx, result) = mpsc::channel();
            poll.running = true;
            poll.next = now + Duration::from_secs(spec.interval_secs.into());
            if std::thread::Builder::new()
                .name("http-monitor".into())
                .stack_size(4 * 1024 * 1024)
                .spawn(move || {
                    let _ = tx.send(spec.check(&agent));
                })
                .is_ok()
            {
                self.flights.push(Flight {
                    key: key.clone(),
                    spec: poll.spec.clone(),
                    result,
                });
            } else {
                changed |= poll.receive(Err(Failure::Connection), now);
            }
        }
        changed
    }
}
