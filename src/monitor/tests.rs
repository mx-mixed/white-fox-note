use super::*;
use crate::{
    config::{Status, Task},
    tasks,
    tests::{click, test_app},
};
use chrono::{FixedOffset, TimeZone};
use serde_json::json;
use slint::{ComponentHandle, Model, PhysicalSize};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

fn timed_label() -> Value {
    json!({"labels":[{"id":"label","title":"工作","tasks":[
        {"id":"one","title":"日报","program":"cmd.exe","alarm_cron":["0 14 * * MON","24 16 * * TUE"]},
        {"id":"two","title":"邮件","program":"cmd.exe","alarm_cron":"0 17 * * *","alarm":{"follow_label":false}}
    ]}]})
}

fn time(day: u32, h: u32, m: u32) -> chrono::DateTime<FixedOffset> {
    FixedOffset::east_opt(8 * 3600)
        .unwrap()
        .with_ymd_and_hms(2026, 12, day, h, m, 0)
        .unwrap()
}

#[test]
fn deadlines_track_independent_tasks_across_restarts_resets_and_missed_minutes() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app(dir.path(), timed_label());
    app.reset_labels_at(&time(7, 13, 59));
    assert!(app.active_alarms().next().is_none());
    app.reset_labels_at(&time(7, 14, 0));
    assert!(app.panel.get_tasks().row_data(0).unwrap().alarm);
    assert!(app.sidebar.get_labels().row_data(0).unwrap().alarm);
    assert!(!app.panel.get_tasks().row_data(1).unwrap().alarm);
    app.workspace.page = crate::labels::Page::Notes;
    app.refresh();
    assert!(app.sidebar.get_nav_alarm());
    app.workspace.page = crate::labels::Page::Home;
    app.prefs = crate::config::read_json(&dir.path().join("preferences.json")).unwrap();
    app.reset_labels_at(&time(7, 14, 6));
    assert!(app.prefs.overdue_since("label", "one").is_some());
    let label = &app.config.labels[0];
    let task = &label.tasks[0];
    assert!(app.prefs.record_completion(label, task, true));
    assert!(app.prefs.overdue_since("label", "one").is_none());
    assert!(app.prefs.record_completion(label, task, false));
    app.reset_labels_at(&time(7, 18, 0));
    assert!(app.prefs.overdue_since("label", "one").is_none());
    assert!(app.prefs.overdue_since("label", "two").is_some());
    assert!(!app.sidebar.get_labels().row_data(0).unwrap().alarm);
    app.reset_labels_at(&time(8, 0, 0));
    assert!(app.active_alarms().next().is_none());
    let label = &app.config.labels[0];
    app.prefs.record_completion(label, &label.tasks[0], true);
    app.prefs = serde_json::from_value(json!(app.prefs)).unwrap();
    app.reset_labels_at(&time(8, 16, 25));
    assert!(app.active_alarms().next().is_none());
    app.reset_labels_at(&time(14, 15, 30));
    assert!(app.prefs.overdue_since("label", "one").is_some());
    assert!(app.prefs.statuses["label"] == Status::Pending);
}

#[test]
fn adding_a_schedule_keeps_an_existing_success_and_rearms_on_each_new_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let mut data = timed_label();
    data["labels"][0]["tasks"][0]["alarm_cron"] = Value::Null;
    fs::write(&path, data.to_string()).unwrap();
    let mut app = test_app(dir.path(), data);
    let (key, task) = app.task(0).unwrap();
    app.finish_task(
        key.clone(),
        task,
        tasks::ResultView {
            ok: true,
            text: String::new(),
        },
    );
    app.toggle_edit();
    app.edit_task("one");
    let mut form = app.panel.get_task_form();
    form.alarm_cron = "* * * * *".into();
    app.save_task_edit(form);
    let label = &app.config.labels[0];
    assert!(app.prefs.task_completed(label, &label.tasks[0]));
    assert!(!app.monitors.task(&key).0);
    let minute = chrono::Local::now() + chrono::TimeDelta::days(1);
    let start = Instant::now();
    app.prefs.apply_scheduled_resets(&app.config, &minute);
    app.prefs.check_deadlines(&app.config, &minute);
    app.monitors.sync(&app.config, &app.prefs, start);
    let later = start + Duration::from_secs(60);
    app.monitors.sync(&app.config, &app.prefs, later);
    assert_eq!(app.monitors.watches[&key].raised(), Some(start));
    app.prefs
        .check_deadlines(&app.config, &(minute + chrono::TimeDelta::minutes(1)));
    app.monitors.sync(&app.config, &app.prefs, later);
    assert_eq!(app.monitors.watches[&key].raised(), Some(later));
}

#[test]
fn finishing_a_task_stops_its_alarm_without_completing_the_label() {
    let dir = tempfile::tempdir().unwrap();
    let mut data = timed_label();
    data["labels"][0]["tasks"][0]["alarm_cron"] = json!("* * * * *");
    let mut app = test_app(dir.path(), data);
    app.check_scheduled_resets();
    let (key, task) = app.task(0).unwrap();
    let finish = |app: &mut crate::App, ok| {
        app.finish_task(
            key.clone(),
            task.clone(),
            tasks::ResultView {
                ok,
                text: String::new(),
            },
        )
    };
    finish(&mut app, false);
    assert!(app.monitors.task(&key).0);
    finish(&mut app, true);
    assert!(!app.monitors.task(&key).0);
    assert!(!app.panel.get_tasks().row_data(0).unwrap().alarm);
    assert!(app.prefs.statuses.is_empty());
}

#[test]
fn rhai_handles_different_json_shapes_without_evaluating_response_strings() {
    let mut spec = HttpMonitor {
        url: "http://127.0.0.1/".into(),
        ..Default::default()
    };
    assert_eq!(spec.evaluate(json!({"alarm":true})), Ok(true));
    assert_eq!(spec.evaluate(json!({})), Err(Failure::Rule));
    spec.rhai = r#"fn alarm(json) { json.data[0].status == "paused" || json.code >= 500 }"#.into();
    spec.validate().unwrap();
    assert_eq!(
        spec.evaluate(json!({"data":[{"status":"paused"}],"code":200})),
        Ok(true)
    );
    assert_eq!(
        spec.evaluate(json!({"data":[{"status":"loop {}"}],"code":200})),
        Ok(false)
    );
    spec.rhai = "json.items[0]".into();
    assert_eq!(spec.evaluate(json!({"items":["true"]})), Err(Failure::Rule));
    spec.rhai = "loop {}".into();
    assert_eq!(spec.evaluate(json!(null)), Err(Failure::Rule));
    for rule in [
        "fn alarm() {true}",
        "json.status ==",
        "import \"disk\" as lib; true",
    ] {
        spec.rhai = rule.into();
        assert!(spec.validate().is_err(), "{rule}");
    }
}

#[test]
fn consecutive_errors_require_recovery_and_do_not_restart_the_sound() {
    let now = Instant::now();
    let mut p = Poll::new(&HttpMonitor::default(), now);
    p.receive(Err(Failure::Connection), now);
    p.receive(Err(Failure::Connection), now);
    assert_eq!(p.raised, None);
    p.receive(Ok(false), now);
    assert_eq!(p.failures, 0);
    for _ in 0..3 {
        p.receive(Err(Failure::Connection), now);
    }
    assert_eq!(p.raised, Some(now));
    let later = now + Duration::from_secs(40);
    p.receive(Ok(true), later);
    assert_eq!(p.raised, Some(now));
    assert_eq!(p.failures, 0);
    p.receive(Err(Failure::Rule), later);
    assert_eq!(p.raised, Some(now));
    p.receive(Ok(false), later);
    assert_eq!(p.raised, None);
}

#[test]
fn real_http_polling_sends_parameters_and_isolates_alarm_sources() {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = server.local_addr().unwrap();
    let handler = thread::spawn(move || {
        for (status, body) in [
            (503, ""),
            (503, ""),
            (200, r#"{"pause":true}"#),
            (200, r#"{"pause":false}"#),
            (200, "invalid"),
        ] {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            loop {
                let n = reader.read_line(&mut request).unwrap();
                assert!(n > 0);
                if request.ends_with("\r\n\r\n") {
                    break;
                }
            }
            assert!(request.starts_with("POST /check?region=1&id=x+y HTTP/1.1"));
            assert!(request.to_lowercase().contains("x-mode: check"));
            let mut sent = [0; 7];
            reader.read_exact(&mut sent).unwrap();
            assert_eq!(&sent, br#"{"a":1}"#);
            write!(
                stream,
                "HTTP/1.1 {status} Status\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut data = timed_label();
    let t = &mut data["labels"][0]["tasks"][0];
    t["alarm_cron"] = json!("* * * * *");
    t["http_monitor"] = json!({"url":format!("http://{addr}/check?region=1"),"method":"POST","headers":{"X-Mode":"check"},
        "params":{"id":"x y"},"body":{"a":1},"interval_secs":2,"timeout_secs":2,"failure_threshold":2,"rhai":"json.pause"});
    let config: Config = serde_json::from_value(data).unwrap();
    let mut prefs = Preferences::default();
    let mut monitors = Monitors::default();
    let start = Instant::now();
    let key = ("label".into(), "one".into());
    monitors.sync(&config, &prefs, start);
    for i in 0..5 {
        let now = start + Duration::from_secs(i * 2);
        if i == 3 {
            prefs.check_deadlines(&config, &time(7, 14, 0));
            monitors.sync(&config, &prefs, now);
        }
        monitors.tick(now);
        assert_eq!(monitors.flights.len(), 1);
        let stop = Instant::now() + Duration::from_secs(6);
        while !monitors.flights.is_empty() {
            assert!(Instant::now() < stop);
            thread::sleep(Duration::from_millis(10));
            monitors.tick(now);
        }
        let (active, message) = monitors.task(&key);
        assert_eq!(active, (1..=3).contains(&i), "{i} {message}");
        match i {
            0 => assert!(message.contains("503 1/2")),
            1 => assert!(message.contains("503 2/2")),
            2 => assert_eq!(message, "接口返回报警"),
            3 => {
                assert_eq!(message, "到期未完成");
                let label = &config.labels[0];
                prefs.record_completion(label, &label.tasks[0], true);
                monitors.sync(&config, &prefs, now);
            }
            _ => assert!(message.contains("JSON")),
        }
        monitors.tick(now + Duration::from_secs(1));
        assert!(monitors.flights.is_empty());
    }
    handler.join().unwrap();
}

#[test]
fn late_replies_cannot_raise_alarms_after_reconfiguration_or_trash() {
    let mut data = timed_label();
    data["labels"][0]["tasks"][0]["http_monitor"] = json!({"url":"https://example.invalid/"});
    let mut config: Config = serde_json::from_value(data).unwrap();
    let mut prefs = Preferences::default();
    let mut monitors = Monitors::default();
    let start = Instant::now();
    let key: TaskKey = ("label".into(), "one".into());
    monitors.sync(&config, &prefs, start);
    let spec = monitors.watches[&key].poll.as_ref().unwrap().spec.clone();
    let (tx, result) = mpsc::channel();
    monitors.flights.push(Flight {
        key: key.clone(),
        spec,
        result,
    });
    config.labels[0].tasks[0]
        .http_monitor
        .as_mut()
        .unwrap()
        .interval_secs = 5;
    monitors.sync(&config, &prefs, start + Duration::from_secs(1));
    tx.send(Ok(true)).unwrap();
    monitors.tick(start);
    assert!(!monitors.task(&key).0);
    prefs.labels.trash.insert("label".into());
    monitors.sync(&config, &prefs, start);
    assert!(monitors.watches.is_empty());
}

#[test]
fn task_editor_keeps_alarm_settings_and_rejects_invalid_rules_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("labels.json");
    let settings = timed_label();
    fs::write(&path, settings.to_string()).unwrap();
    let mut app = test_app(dir.path(), settings);
    app.toggle_edit();
    app.edit_task("one");
    let panel = app.panel.clone_strong();
    panel.on_next_alarm(|text| crate::manager::task_editor::next_alarm(&text));
    panel.show().unwrap();
    let window = panel.window();
    window.set_size(PhysicalSize::new(368, 515));
    click(window, 60., 484.);
    click(window, 195., 246.);
    assert!(panel.get_task_form().alarm_cron.contains("0 22 * * *"));
    click(window, 180., 81.);
    click(window, 325., 124.);
    let mut form = panel.get_task_form();
    assert!(form.monitor_enabled);
    form.url = "http://127.0.0.1:9000/status".into();
    form.post = true;
    form.body = r#"{"q":"日报"}"#.into();
    form.params = r#"{"id":32}"#.into();
    form.headers = r#"{"X-Mode":"one"}"#.into();
    form.rule = "json.code == 2".into();
    form.interval = "9".into();
    form.timeout = "6".into();
    form.threshold = "4".into();
    form.sound = true;
    form.glow = true;
    form.follow_label = false;
    app.save_task_edit(form);
    assert!(!panel.get_task_form_open(), "{}", panel.get_note_error());
    let saved = Config::load(&path).unwrap();
    let t: &Task = &saved.labels[0].tasks[0];
    assert_eq!(t.alarm_cron.as_ref().unwrap().entries().len(), 3);
    let spec = t.http_monitor.as_ref().unwrap();
    assert_eq!(
        (
            spec.interval_secs,
            spec.timeout_secs,
            spec.failure_threshold
        ),
        (9, 6, 4)
    );
    assert!(
        t.alarm_options().screen_glow && t.alarm_options().sound && !t.alarm_options().follow_label
    );
    app.edit_task("one");
    let mut form = panel.get_task_form();
    assert!(form.monitor_enabled && form.post);
    assert_eq!(form.rule, "json.code == 2");
    assert_eq!(form.body, r#"{"q":"日报"}"#);
    let before = fs::read(&path).unwrap();
    for (url, rule, threshold) in [
        ("file:///tmp/a", "true", "2"),
        ("http://localhost", "json.", "2"),
        ("http://localhost", "true", "0"),
    ] {
        form.url = url.into();
        form.rule = rule.into();
        form.threshold = threshold.into();
        app.save_task_edit(form.clone());
        assert!(panel.get_task_form_open());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    form.monitor_enabled = false;
    form.alarm_cron = "".into();
    app.save_task_edit(form);
    let saved = Config::load(&path).unwrap();
    let paused = saved.labels[0].tasks[0].http_monitor.as_ref().unwrap();
    assert!(!paused.enabled);
    assert_eq!(paused.url, spec.url);
    assert_eq!(paused.rhai, spec.rhai);
    assert!(saved.labels[0].tasks[0].alarm_cron.is_none());
    assert!(app.monitors.watches.is_empty());
    app.edit_task("one");
    let mut form = panel.get_task_form();
    assert!(!form.monitor_enabled && form.post);
    form.monitor_enabled = true;
    app.save_task_edit(form);
    assert_eq!(app.monitors.watches.len(), 1);
}
