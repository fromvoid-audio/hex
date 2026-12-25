//! Isolated CLI runner for `--screenshot-showcase` release screenshot capture.
//!
//! Launches a disposable GPUI window with the deterministic showcase project
//! and isolated preferences, renders the frame offscreen via Metal GPU, writes
//! raw RGBA8 pixels and metadata atomically, and exits cleanly.

use gpui::Application;
use hex_ui::{ScreenshotShowcaseConfig, ScreenshotShowcaseView};
use std::{
    ffi::OsString,
    io::Write,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{TryRecvError, sync_channel},
    },
    time::Duration,
};

/// Run screenshot showcase mode if `--screenshot-showcase` is the first CLI
/// argument; returns `None` for ordinary desktop launches.
pub(super) fn maybe_run() -> Option<ExitCode> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--screenshot-showcase")) {
        return None;
    }
    match parse_args(arguments).and_then(run) {
        Ok(()) => Some(ExitCode::SUCCESS),
        Err(error) => {
            let _ = writeln!(
                std::io::stderr().lock(),
                "screenshot showcase failed: {error}"
            );
            Some(ExitCode::FAILURE)
        }
    }
}

fn next_string(
    flag: &str,
    arguments: &mut impl Iterator<Item = OsString>,
) -> Result<String, String> {
    let raw = arguments
        .next()
        .ok_or_else(|| format!("{flag} requires a value"))?;
    raw.into_string()
        .map_err(|_| format!("{flag} value must be valid utf-8"))
}

fn next_path(
    flag: &str,
    arguments: &mut impl Iterator<Item = OsString>,
) -> Result<PathBuf, String> {
    arguments
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{flag} requires a path"))
}

pub(crate) fn parse_args(
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<ScreenshotShowcaseConfig, String> {
    let mut work_dir = None;
    let mut output_rgba = None;
    let mut meta_file = None;
    let mut view = ScreenshotShowcaseView::Arrangement;
    let mut device = None;
    let mut width = None;
    let mut height = None;
    let mut timeout_secs = None;

    while let Some(arg) = arguments.next() {
        let Some(flag) = arg.to_str() else {
            return Err("screenshot showcase flags must be valid utf-8".into());
        };
        match flag {
            "--work-dir" => work_dir = Some(next_path(flag, &mut arguments)?),
            "--output-rgba" => output_rgba = Some(next_path(flag, &mut arguments)?),
            "--meta-file" => meta_file = Some(next_path(flag, &mut arguments)?),
            "--view" => {
                let value = next_string(flag, &mut arguments)?;
                view = ScreenshotShowcaseView::parse(&value)?;
            }
            "--device" => device = Some(next_string(flag, &mut arguments)?),
            "--width" => {
                let value = next_string(flag, &mut arguments)?;
                let parsed = value
                    .parse::<f32>()
                    .map_err(|_| format!("invalid --width '{value}'"))?;
                width = Some(parsed);
            }
            "--height" => {
                let value = next_string(flag, &mut arguments)?;
                let parsed = value
                    .parse::<f32>()
                    .map_err(|_| format!("invalid --height '{value}'"))?;
                height = Some(parsed);
            }
            "--timeout" => {
                let value = next_string(flag, &mut arguments)?;
                let parsed = value
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout '{value}'"))?;
                timeout_secs = Some(parsed);
            }
            other => return Err(format!("unknown screenshot showcase flag '{other}'")),
        }
    }

    let mut config = ScreenshotShowcaseConfig::new(
        work_dir.ok_or("missing required --work-dir")?,
        output_rgba.ok_or("missing required --output-rgba")?,
        meta_file.ok_or("missing required --meta-file")?,
    );
    config.view = view;
    config.device = device;
    if let Some(width) = width {
        config.width = width;
    }
    if let Some(height) = height {
        config.height = height;
    }
    if let Some(timeout_secs) = timeout_secs {
        config.timeout_secs = timeout_secs;
    }
    config.validate()?;
    Ok(config)
}

fn run(config: ScreenshotShowcaseConfig) -> Result<(), String> {
    let (sender, receiver) = sync_channel::<Result<(), String>>(1);
    let completed = Arc::new(AtomicBool::new(false));
    let run_completed = Arc::clone(&completed);
    let quit_completed = Arc::clone(&completed);

    let application = Application::new().with_assets(hex_ui::assets::HexAssets);
    application.run(move |cx| {
        cx.on_app_quit(move |_| {
            if !quit_completed.load(Ordering::Acquire) {
                std::process::exit(1);
            }
            async {}
        })
        .detach();
        let done = Arc::clone(&completed);
        cx.spawn(async move |cx| {
            loop {
                match receiver.try_recv() {
                    Ok(Ok(())) => {
                        done.store(true, Ordering::Release);
                        let _ = cx.update(|cx| cx.quit());
                        break;
                    }
                    Ok(Err(error)) => {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "screenshot showcase failed: {error}"
                        );
                        std::process::exit(1);
                    }
                    Err(TryRecvError::Disconnected) => std::process::exit(1),
                    Err(TryRecvError::Empty) => {}
                }
                cx.background_executor()
                    .timer(Duration::from_millis(15))
                    .await;
            }
        })
        .detach();
        if let Err(error) = hex_ui::open_screenshot_showcase(cx, config, sender.clone()) {
            let _ = sender.try_send(Err(error));
        }
    });

    if run_completed.load(Ordering::Acquire) {
        Ok(())
    } else {
        Err("screenshot showcase stopped before completion".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_args(values: &[&str]) -> impl Iterator<Item = OsString> {
        values
            .iter()
            .map(|s| OsString::from(*s))
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn parse_args_accepts_valid_flags_and_defaults() {
        let base = std::env::temp_dir();
        let work_s = base.join("hex-shot-work").to_string_lossy().into_owned();
        let rgba_s = base.join("hex-shot.rgba").to_string_lossy().into_owned();
        let meta_s = base.join("hex-shot.json").to_string_lossy().into_owned();

        let config = parse_args(os_args(&[
            "--work-dir",
            &work_s,
            "--output-rgba",
            &rgba_s,
            "--meta-file",
            &meta_s,
        ]))
        .expect("valid default args");
        assert_eq!(config.view, ScreenshotShowcaseView::Arrangement);
        assert_eq!(config.width, 1500.0);
        assert_eq!(config.height, 920.0);
        assert_eq!(config.timeout_secs, 30);

        let console = parse_args(os_args(&[
            "--work-dir",
            &work_s,
            "--output-rgba",
            &rgba_s,
            "--meta-file",
            &meta_s,
            "--view",
            "console",
            "--width",
            "1600",
            "--height",
            "960",
            "--timeout",
            "45",
        ]))
        .expect("valid custom args");
        assert_eq!(console.view, ScreenshotShowcaseView::Console);
        assert_eq!(console.width, 1600.0);
        assert_eq!(console.height, 960.0);
        assert_eq!(console.timeout_secs, 45);
    }

    #[test]
    fn parse_args_rejects_missing_required_or_invalid_values() {
        assert!(parse_args(os_args(&[])).is_err());
        assert!(parse_args(os_args(&["--unknown"])).is_err());
        let base = std::env::temp_dir();
        let work_s = base.join("work").to_string_lossy().into_owned();
        let rgba_s = base.join("frame.rgba").to_string_lossy().into_owned();
        let meta_s = base.join("meta.json").to_string_lossy().into_owned();
        assert!(
            parse_args(os_args(&[
                "--work-dir",
                &work_s,
                "--output-rgba",
                &rgba_s,
                "--meta-file",
                &meta_s,
                "--view",
                "invalid",
            ]))
            .is_err()
        );
        assert!(
            parse_args(os_args(&[
                "--work-dir",
                "relative",
                "--output-rgba",
                &rgba_s,
                "--meta-file",
                &meta_s,
            ]))
            .is_err()
        );
    }
}
