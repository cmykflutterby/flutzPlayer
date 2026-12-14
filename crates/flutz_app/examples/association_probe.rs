#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let specs = flutz_app::windows_file_association_specs();
    for (extension, prog_id, friendly_name) in &specs {
        println!(
            "extension={} prog_id={} friendly_name={} status=ok",
            extension, prog_id, friendly_name
        );
    }
    let required = [
        (".nsf", "flutzplayer.nsf", "Nintendo Sound Format"),
        (
            ".nsfe",
            "flutzplayer.nsfe",
            "Extended Nintendo Sound Format",
        ),
        (
            ".fns",
            "flutzplayer.fns",
            "flutzPlayer Flutz chiptune project wrapper",
        ),
        (".fplist", "flutzplayer.fplist", "flutzPlayer Playlist"),
    ];
    for (extension, prog_id, friendly_name) in required {
        let found = specs.iter().any(|(e, p, f)| {
            e.as_str() == extension && p.as_str() == prog_id && f.as_str() == friendly_name
        });
        if !found {
            return Err(
                format!("missing association {extension} {prog_id} {friendly_name}").into(),
            );
        }
    }
    println!("status=ok");
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    println!("status=ok unsupported_platform=non-windows");
}
