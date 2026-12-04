use crate::{config::Task, desktop};
use std::{
    fs,
    io::{self, Read},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
    thread,
};
use windows_sys::Win32::{Foundation::RECT, System::Threading::CREATE_NO_WINDOW};

pub struct ResultView {
    pub ok: bool,
    pub text: String,
}

pub fn execute(task: &Task, config_dir: &Path) -> ResultView {
    match run(task, config_dir) {
        Ok(result) => result,
        Err(err) => ResultView {
            ok: false,
            text: format!("执行失败：{err}"),
        },
    }
}

fn run(task: &Task, config_dir: &Path) -> io::Result<ResultView> {
    let cwd = task
        .cwd
        .as_ref()
        .map_or_else(|| config_dir.to_owned(), |dir| config_dir.join(dir));
    let configured = Path::new(&task.program);
    let program = if configured.is_relative() && configured.components().count() > 1 {
        cwd.join(configured)
    } else {
        configured.to_owned()
    };
    let mut command = Command::new(program);
    let _rdp_profile = if task.fit_work_area {
        let address = task
            .remote_desktop_address()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "缺少有效的远程桌面地址"))?;
        let bounds = desktop::work_area()?;
        let profile = tempfile::tempdir()?;
        let path = profile.path().join("远程电脑.rdp");
        fs::write(&path, rdp_profile(address, bounds))?;
        command.arg(&path);
        Some(profile)
    } else {
        command.args(&task.args);
        None
    };
    let mut child = command
        .current_dir(cwd)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (status, stdout, stderr) = thread::scope(|scope| {
        let stdout = scope.spawn(|| capture(stdout));
        let stderr = scope.spawn(|| capture(stderr));
        (child.wait(), stdout.join().unwrap(), stderr.join().unwrap())
    });
    let status = status?;
    let mut lines = vec![if status.success() {
        "运行成功".into()
    } else {
        format!("退出码 {}", status.code().unwrap_or(-1))
    }];
    for output in [stdout?, stderr?] {
        let output = output.trim();
        if !output.is_empty() {
            lines.push(output.to_owned());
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
         prompt for credentials:i:0\r\n"
    )
    .encode_utf16()
    .flat_map(u16::to_le_bytes)
    .collect()
}

fn capture(mut pipe: impl Read) -> io::Result<String> {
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
    let mut output = decode_output(&kept);
    if truncated {
        output.push_str("\n…输出已截断");
    }
    Ok(output)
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
        assert!(profile.contains("prompt for credentials:i:0\r\n"));
    }
}
