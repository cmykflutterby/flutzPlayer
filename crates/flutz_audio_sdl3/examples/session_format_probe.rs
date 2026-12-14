//! Checks the session output-format rule: the most channels wins, then the highest rate at that
//! channel count; zero entries are ignored. Pure selection, no device is opened.

use flutz_audio_sdl3::{select_session_format, AudioDeviceFormat};

fn format(sample_rate: u32, channels: u16) -> AudioDeviceFormat {
    AudioDeviceFormat {
        sample_rate,
        channels,
    }
}

fn check(
    label: &str,
    formats: &[AudioDeviceFormat],
    expected: Option<AudioDeviceFormat>,
) -> Result<(), String> {
    let selected = select_session_format(formats);
    if selected != expected {
        return Err(format!("{label}: expected {expected:?}, selected {selected:?}"));
    }
    println!("case={label} selected={selected:?} status=ok");
    Ok(())
}

fn main() -> Result<(), String> {
    check(
        "stereo_beats_higher_rate_mono",
        &[format(96_000, 1), format(48_000, 2)],
        Some(format(48_000, 2)),
    )?;
    check(
        "surround_beats_higher_rate_stereo",
        &[format(96_000, 1), format(48_000, 2), format(44_100, 6)],
        Some(format(44_100, 6)),
    )?;
    check(
        "highest_rate_at_same_channels",
        &[format(44_100, 2), format(96_000, 2), format(48_000, 2)],
        Some(format(96_000, 2)),
    )?;
    check(
        "zero_entries_ignored",
        &[format(0, 8), format(192_000, 0), format(48_000, 2)],
        Some(format(48_000, 2)),
    )?;
    check("nothing_usable", &[format(0, 2)], None)?;
    println!("session_format_probe status=ok");
    Ok(())
}
