use crate::{
    config::{CommandVariable, CompleteOn, Task, is_variable_name},
    desktop,
};
use std::{
    collections::{HashMap, hash_map::Entry},
    fs,
    io::{self, Read},
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
};
use windows_sys::Win32::{Foundation::RECT, System::Threading::CREATE_NO_WINDOW};

pub struct ResultView {
    pub ok: bool,
    pub text: String,
}

impl ResultView {
    fn from_result(result: io::Result<Self>) -> Self {
        match result {
            Ok(result) => result,
            Err(err) => Self {
                ok: false,
                text: format!("执行失败：{err}"),
            },
        }
    }
}

pub fn execute(
    task: &Task,
    variables: Option<&HashMap<String, CommandVariable>>,
    config_dir: &Path,
    completed: impl FnOnce(ResultView),
) {
    let (mut child, profile) = match launch(task, variables, config_dir) {
        Ok(launched) => launched,
        Err(err) => return completed(ResultView::from_result(Err(err))),
    };
    if task.complete_on == CompleteOn::Start {
        completed(ResultView {
            ok: true,
            text: "进程已启动".into(),
        });
        // Keep the temporary RDP profile alive while MSTSC can still read it.
        if profile.is_some() {
            let _ = child.wait();
        }
    } else {
        completed(ResultView::from_result(task_result(child)));
    }
}

fn command(program: &str, cwd: Option<&Path>, config_dir: &Path) -> Command {
    let cwd = working_directory(cwd, config_dir);
    let configured = Path::new(program);
    let program = if configured.is_relative() && configured.components().count() > 1 {
        cwd.join(configured)
    } else {
        configured.to_owned()
    };
    let mut command = Command::new(program);
    command
        .current_dir(cwd)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null());
    command
}

pub fn working_directory(cwd: Option<&Path>, config_dir: &Path) -> std::path::PathBuf {
    cwd.map_or_else(|| config_dir.to_owned(), |dir| config_dir.join(dir))
}

pub fn plugin_command(
    task: &Task,
    variables: Option<&HashMap<String, CommandVariable>>,
    config_dir: &Path,
) -> io::Result<Command> {
    let mut command = command(&task.program, task.cwd.as_deref(), config_dir);
    command.args(resolved_args(task, variables, config_dir)?.as_ref());
    Ok(command)
}

fn resolved_args<'a>(
    task: &'a Task,
    variables: Option<&HashMap<String, CommandVariable>>,
    config_dir: &Path,
) -> io::Result<std::borrow::Cow<'a, [String]>> {
    match variables {
        Some(variables) => Ok(expand_args(&task.args, variables, config_dir)?.into()),
        None => Ok(task.args.as_slice().into()),
    }
}

fn launch(
    task: &Task,
    variables: Option<&HashMap<String, CommandVariable>>,
    config_dir: &Path,
) -> io::Result<(Child, Option<tempfile::TempDir>)> {
    let args = resolved_args(task, variables, config_dir)?;
    let mut command = command(&task.program, task.cwd.as_deref(), config_dir);
    let rdp_profile_dir = if task.fit_work_area {
        let address = Task::remote_desktop_address(&args)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "缺少有效的远程桌面地址"))?;
        let bounds = desktop::work_area()?;
        let profile = tempfile::tempdir()?;
        let path = profile.path().join("远程电脑.rdp");
        fs::write(&path, rdp_profile(address, bounds))?;
        command.arg(&path);
        Some(profile)
    } else {
        command.args(args.as_ref());
        None
    };
    let output = if task.complete_on == CompleteOn::Exit {
        Stdio::piped
    } else {
        Stdio::null
    };
    let child = command.stdout(output()).stderr(output()).spawn()?;
    Ok((child, rdp_profile_dir))
}

fn expand_args(
    args: &[String],
    variables: &HashMap<String, CommandVariable>,
    config_dir: &Path,
) -> io::Result<Vec<String>> {
    let mut values = HashMap::new();
    args.iter()
        .map(|arg| {
            let mut remaining = arg.as_str();
            let mut expanded = String::new();
            while let Some((prefix, token)) = remaining.split_once("{{") {
                let Some((name, suffix)) = token.split_once("}}") else {
                    break;
                };
                expanded.push_str(prefix);
                if is_variable_name(name) {
                    let value = match values.entry(name) {
                        Entry::Occupied(cached) => cached.into_mut(),
                        Entry::Vacant(slot) => {
                            let variable = variables.get(name).ok_or_else(|| {
                                io::Error::new(
                                    io::ErrorKind::InvalidInput,
                                    format!("未配置参数变量：{name}"),
                                )
                            })?;
                            let value = resolve_variable(variable, config_dir).map_err(|err| {
                                io::Error::new(err.kind(), format!("变量 {name}：{err}"))
                            })?;
                            slot.insert(value)
                        }
                    };
                    expanded.push_str(value);
                } else {
                    expanded.push_str("{{");
                    expanded.push_str(name);
                    expanded.push_str("}}");
                }
                remaining = suffix;
            }
            expanded.push_str(remaining);
            Ok(expanded)
        })
        .collect()
}

fn resolve_variable(variable: &CommandVariable, config_dir: &Path) -> io::Result<String> {
    let child = command(&variable.program, variable.cwd.as_deref(), config_dir)
        .args(&variable.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (status, stdout, stderr) = wait_for_output(child)?;
    if !status.success() {
        return Err(io::Error::other(
            [exit_message(status), stderr.display()]
                .into_iter()
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }
    if stdout.truncated {
        return Err(io::Error::other("命令输出过长"));
    }
    let value = stdout.text.trim_end_matches(['\r', '\n']);
    if value.trim().is_empty() {
        return Err(io::Error::other("命令未输出参数值"));
    }
    Ok(value.to_owned())
}

fn wait_for_output(mut child: Child) -> io::Result<(ExitStatus, CapturedOutput, CapturedOutput)> {
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (status, stdout, stderr) = thread::scope(|scope| {
        let stdout = scope.spawn(|| capture(stdout));
        let stderr = scope.spawn(|| capture(stderr));
        (child.wait(), stdout.join().unwrap(), stderr.join().unwrap())
    });
    Ok((status?, stdout?, stderr?))
}

fn exit_message(status: ExitStatus) -> String {
    if status.success() {
        "运行成功".into()
    } else {
        format!("退出码 {}", status.code().unwrap_or(-1))
    }
}

fn task_result(child: Child) -> io::Result<ResultView> {
    let (status, stdout, stderr) = wait_for_output(child)?;
    let mut lines = vec![exit_message(status)];
    for output in [stdout.display(), stderr.display()] {
        if !output.is_empty() {
            lines.push(output);
        }
    }
    Ok(ResultView {
        ok: status.success(),
        text: lines.join("\n"),
    })
}

fn rdp_profile(address: &str, bounds: RECT) -> Vec<u8> {
    let RECT {
        left,
        top,
        right,
        bottom,
    } = bounds;
    let width = right - left;
    let height = bottom - top;
    // Use a maximized window so the local AppBar and taskbar stay outside the connection.
    // MSTSC resolves the login through Windows Credential Manager using the server name.
    format!(
        "\u{feff}full address:s:{address}\r\n\
         screen mode id:i:1\r\n\
         use multimon:i:0\r\n\
         desktopwidth:i:{width}\r\n\
         desktopheight:i:{height}\r\n\
         winposstr:s:0,3,{left},{top},{right},{bottom}\r\n\
         smart sizing:i:1\r\n\
         keyboardhook:i:1\r\n\
         prompt for credentials:i:0\r\n"
    )
    .encode_utf16()
    .flat_map(u16::to_le_bytes)
    .collect()
}

struct CapturedOutput {
    text: String,
    truncated: bool,
}

impl CapturedOutput {
    fn display(self) -> String {
        let mut text = self.text.trim().to_owned();
        if self.truncated {
            text.push_str("\n…输出已截断");
        }
        text
    }
}

fn capture(mut pipe: impl Read) -> io::Result<CapturedOutput> {
    const LIMIT: usize = 8192;
    let mut kept = Vec::new();
    let mut chunk = [0; 4096];
    let mut truncated = false;
    loop {
        let count = pipe.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        let room = LIMIT - kept.len();
        kept.extend_from_slice(&chunk[..count.min(room)]);
        truncated |= count > room;
    }
    Ok(CapturedOutput {
        text: decode_output(&kept),
        truncated,
    })
}

fn decode_output(bytes: &[u8]) -> String {
    use windows_sys::Win32::Globalization::{CP_OEMCP, MultiByteToWideChar};

    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    // cmd.exe and legacy console tools commonly emit the Windows OEM encoding.
    let mut text = vec![0u16; bytes.len()];
    let count = unsafe {
        MultiByteToWideChar(
            CP_OEMCP,
            0,
            bytes.as_ptr(),
            bytes.len() as i32,
            text.as_mut_ptr(),
            text.len() as i32,
        )
    };
    if count == 0 {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        String::from_utf16_lossy(&text[..count as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_variable_is_resolved_once_per_run_without_splitting_arguments() {
        let directory = tempfile::tempdir().unwrap();
        let variables = serde_json::from_value(serde_json::json!({
            "yesterday": {
                "program": "powershell.exe",
                "args": [
                    "-NoProfile", "-NonInteractive", "-Command",
                    "Add-Content -LiteralPath calls.txt -Value 1; '2026-12-06'"
                ]
            },
            "title": {
                "program": "powershell.exe",
                "args": ["-NoProfile", "-NonInteractive", "-Command", "'Daily report'"]
            }
        }))
        .unwrap();
        let args = [
            "--date={{yesterday}}",
            "{{yesterday}}/{{yesterday}}",
            "{{title}}",
            "{{ .Name }}",
        ]
        .map(str::to_owned);

        let counter = directory.path().join("calls.txt");
        for run in 1..=2 {
            let resolved = expand_args(&args, &variables, directory.path()).unwrap();
            assert_eq!(
                resolved,
                [
                    "--date=2026-12-06",
                    "2026-12-06/2026-12-06",
                    "Daily report",
                    "{{ .Name }}",
                ]
            );
            assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), run);
        }
    }

    #[test]
    fn failed_or_undefined_variable_stops_the_task_before_launch() {
        let directory = tempfile::tempdir().unwrap();
        let variables = serde_json::from_value(serde_json::json!({
            "bad": {
                "program": "cmd.exe",
                "args": ["/d", "/c", "exit", "/b", "7"]
            }
        }))
        .unwrap();
        let mut task: Task = serde_json::from_value(serde_json::json!({
            "id": "stamp",
            "title": "Write a file",
            "program": "powershell.exe",
            "complete_on": "start",
            "args": ["-NoProfile", "-NonInteractive", "-Command", "Set-Content ran.txt '{{bad}}'"]
        }))
        .unwrap();
        execute(&task, Some(&variables), directory.path(), |result| {
            assert!(!result.ok);
            assert!(result.text.contains("变量 bad：退出码 7"));
        });
        task.args[3] = "Set-Content ran.txt '{{missing}}'".into();
        execute(&task, Some(&variables), directory.path(), |result| {
            assert!(!result.ok);
            assert!(result.text.contains("未配置参数变量：missing"));
        });
        assert!(!directory.path().join("ran.txt").exists());
    }

    #[test]
    fn start_completion_reports_launch_success_instead_of_the_exit_code() {
        let directory = tempfile::tempdir().unwrap();
        let mut task: Task = serde_json::from_value(serde_json::json!({
            "id": "exit-with-error",
            "title": "Exit with error",
            "program": "cmd.exe",
            "args": ["/d", "/c", "exit", "/b", "7"]
        }))
        .unwrap();

        execute(&task, None, directory.path(), |result| {
            assert!(!result.ok);
            assert!(result.text.contains("退出码 7"));
        });
        task.complete_on = CompleteOn::Start;
        execute(&task, None, directory.path(), |result| {
            assert!(result.ok);
            assert_eq!(result.text, "进程已启动");
        });
        task.program = directory.path().join("missing.exe").display().to_string();
        execute(&task, None, directory.path(), |result| assert!(!result.ok));
    }

    #[test]
    fn rdp_profile_maximizes_within_the_reserved_work_area() {
        let bounds = RECT {
            left: 216,
            top: 40,
            right: 2560,
            bottom: 1392,
        };
        let bytes = rdp_profile("localhost:53389", bounds);
        let units = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        let profile = String::from_utf16(&units).unwrap();
        assert!(profile.starts_with("\u{feff}full address:s:localhost:53389\r\n"));
        assert!(profile.contains("screen mode id:i:1\r\n"));
        assert!(profile.contains("desktopwidth:i:2344\r\ndesktopheight:i:1352\r\n"));
        assert!(profile.contains("winposstr:s:0,3,216,40,2560,1392\r\n"));
        assert!(profile.contains("keyboardhook:i:1\r\n"));
        assert!(profile.contains("prompt for credentials:i:0\r\n"));
    }
}
