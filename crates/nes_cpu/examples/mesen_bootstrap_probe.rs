//! Extract the native core bundled in the official Mesen 2 Windows release, without Lua.

use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .ok_or("crate is not under workspace crates")?
        .to_owned();
    let source = root
        .join("_local")
        .join("tools")
        .join("mesen2")
        .join("2.1.1")
        .join("release")
        .join("Mesen.exe");
    let directory = root
        .join("_local")
        .join("runtime-tests")
        .join("mesen2")
        .join("bootstrap-2.1.1");
    fs::create_dir_all(&directory)?;
    let exe = directory.join("Mesen.exe");
    fs::copy(&source, &exe).map_err(|e| format!("cannot copy {}: {e}", source.display()))?;
    let config = directory.join("settings.json");
    if !config.exists() {
        fs::write(&config, b"{}\n")?;
    }
    let mut child = Command::new(&exe)
        .arg("--testrunner")
        .current_dir(&directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err("Mesen dependency extraction did not exit within 30 seconds".into());
        }
        thread::sleep(Duration::from_millis(100));
    };
    // The test runner returns -1 because no ROM was supplied; the dependency extraction
    // happens before that check. A successful exit here would not prove the expected path.
    if status.code() != Some(-1) {
        return Err(
            format!("Mesen dependency extraction returned unexpected status {status}").into(),
        );
    }
    let dll = directory.join("MesenCore.dll");
    if !dll.is_file() || fs::metadata(&dll)?.len() == 0 {
        return Err(format!("Mesen did not extract {}", dll.display()).into());
    }
    println!(
        "PASS: Mesen 2.1.1 extracted native reference core to {}",
        dll.display()
    );
    Ok(())
}
