use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use resonance_core::{config, init_logging, spawn_engine};

use crate::tray::{TrayAction, TrayHandle, TrayState};

pub fn pid_file_path() -> PathBuf {
    config::state_dir().join("background.pid")
}

/// Stops any previously running `--background` instance so the GUI takes over
/// cleanly without double-scrobbling.
pub fn stop_existing_background() {
    let path = pid_file_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        let _ = fs::remove_file(&path);
        return;
    };
    if pid == std::process::id() {
        return;
    }

    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let _ = fs::remove_file(&path);
}

/// Spawns a fresh GUI instance of this binary (used when toggling between
/// Dashboard and Mini-player so Wayland compositors apply the exact window size).
pub fn spawn_gui_process() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.env_remove("APPDIR").env_remove("ARGV0");
    cmd.spawn()?;
    Ok(())
}

/// Spawns this binary in headless `--background` mode (tray + scrobbler, no GPU/window).
pub fn spawn_background_process() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--background")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.env_remove("APPDIR").env_remove("ARGV0");
    cmd.spawn()?;
    Ok(())
}

/// Runs the lightweight headless scrobbler + system tray daemon.
pub fn run_background_daemon() {
    let _logs = init_logging();
    stop_existing_background();

    let pid_path = pid_file_path();
    if let Some(parent) = pid_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&pid_path, std::process::id().to_string());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to initialize background Tokio runtime");

    let initial_cfg = config::read_config().unwrap_or_default();
    let (engine, snap_rx) = spawn_engine(rt.handle(), || {});

    let tray = TrayHandle::try_new(
        TrayState {
            now_playing: initial_cfg.share_now_playing,
            discord: initial_cfg.discord_enabled,
            mini_mode: initial_cfg.mini_mode,
        },
        || {},
    );

    log::info!("Running in background tray mode (PID {})", std::process::id());

    let mut tray = tray;
    let mut current_cfg = initial_cfg;
    let mut open_gui_on_exit = false;

    rt.block_on(async {
        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        #[cfg(unix)]
        let mut sigint =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

        let mut tick = tokio::time::interval(Duration::from_millis(200));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    while let Some(action) = tray.try_recv() {
                        match action {
                            TrayAction::Show => {
                                open_gui_on_exit = true;
                                break;
                            }
                            TrayAction::ToggleMini => {
                                current_cfg = snap_rx.borrow().config.clone();
                                current_cfg.mini_mode = !current_cfg.mini_mode;
                                let _ = config::write_config(&current_cfg);
                                open_gui_on_exit = true;
                                break;
                            }
                            TrayAction::ToggleNowPlaying => {
                                current_cfg = snap_rx.borrow().config.clone();
                                current_cfg.share_now_playing = !current_cfg.share_now_playing;
                                engine.send(resonance_core::EngineCommand::UpdateConfig(
                                    current_cfg.clone(),
                                ));
                            }
                            TrayAction::ToggleDiscord => {
                                current_cfg = snap_rx.borrow().config.clone();
                                current_cfg.discord_enabled = !current_cfg.discord_enabled;
                                engine.send(resonance_core::EngineCommand::UpdateConfig(
                                    current_cfg.clone(),
                                ));
                            }
                            TrayAction::Quit => {
                                engine.shutdown().await;
                                let _ = fs::remove_file(&pid_path);
                                return;
                            }
                        }
                    }
                    if open_gui_on_exit {
                        break;
                    }
                    let snap = snap_rx.borrow();
                    tray.update(TrayState {
                        now_playing: snap.config.share_now_playing,
                        discord: snap.config.discord_enabled,
                        mini_mode: snap.config.mini_mode,
                    });
                }
                _ = async {
                    #[cfg(unix)]
                    {
                        if let Some(ref mut s) = sigterm {
                            let _ = s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    }
                    #[cfg(not(unix))]
                    std::future::pending::<()>().await;
                } => {
                    break;
                }
                _ = async {
                    #[cfg(unix)]
                    {
                        if let Some(ref mut s) = sigint {
                            let _ = s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        let _ = tokio::signal::ctrl_c().await;
                    }
                } => {
                    break;
                }
            }
        }

        engine.shutdown().await;
    });

    let _ = fs::remove_file(&pid_path);
    if open_gui_on_exit
        && let Ok(exe) = std::env::current_exe()
    {
        let mut cmd = Command::new(exe);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.env_remove("APPDIR").env_remove("ARGV0");
        let _ = cmd.spawn();
    }
}
