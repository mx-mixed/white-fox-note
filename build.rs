use std::{env, fs, path::PathBuf, process::Command};

const REVISION: &str = "5290ade2e12b3e74db9789a24c6329c95a6b737b";

fn run(command: &mut Command) {
    let output = command
        .output()
        .unwrap_or_else(|err| panic!("{command:?}: {err}"));
    assert!(
        output.status.success(),
        "{command:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn main() {
    println!("cargo:rerun-if-changed=engine/Host.cs");
    println!("cargo:rerun-if-changed=engine/DisplayWeave-LICENSE.txt");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=DISPLAYWEAVE_REVISION={REVISION}");
    assert!(
        env::var("TARGET")
            .unwrap()
            .starts_with("x86_64-pc-windows-"),
        "White Fox Note requires a Windows x64 target"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let source = out.join(REVISION);
    if !source
        .join("src/DisplayWeave.Core/RegionService.cs")
        .is_file()
    {
        fs::create_dir_all(&source).unwrap();
        run(Command::new("git")
            .current_dir(&source)
            .args(["init", "--quiet"]));
        run(Command::new("git").current_dir(&source).args([
            "fetch",
            "--depth=1",
            "https://github.com/alexchaoss/DisplayWeave.git",
            REVISION,
        ]));
        run(Command::new("git").current_dir(&source).args([
            "checkout",
            "--quiet",
            "--detach",
            "FETCH_HEAD",
        ]));
    }
    let compiler = PathBuf::from(env::var_os("WINDIR").unwrap())
        .join(r"Microsoft.NET\Framework64\v4.0.30319\csc.exe");
    let mut sources: Vec<_> = fs::read_dir(source.join(r"src\DisplayWeave.Core"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "cs"))
        .collect();
    sources.sort();
    let host = out.join("WhiteFox.DisplayWeave.exe");
    let engine = env::current_dir().unwrap().join("engine");
    let license = engine.join("DisplayWeave-LICENSE.txt");
    run(Command::new(compiler)
        .args([
            "/noconfig",
            "/nologo",
            "/target:exe",
            "/platform:x64",
            "/optimize+",
            "/reference:System.dll",
            "/reference:System.Core.dll",
            "/reference:System.Drawing.dll",
            "/reference:System.Xml.dll",
        ])
        .arg(format!("/out:{}", host.display()))
        .arg(format!(
            "/resource:{},DisplayWeave.LICENSE",
            license.display()
        ))
        .arg(engine.join("Host.cs"))
        .args(sources));
    slint_build::compile_with_config(
        "ui/main.slint",
        slint_build::CompilerConfiguration::new().with_style("fluent-light".into()),
    )
    .unwrap();
}
