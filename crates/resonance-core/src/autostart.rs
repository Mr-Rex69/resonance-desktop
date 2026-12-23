use anyhow::Result;

pub fn is_enabled() -> bool {
    platform::is_enabled()
}

pub fn set_enabled(enabled: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    platform::set_enabled(enabled, &exe)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};

    fn desktop_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("autostart")
            .join("resonance-desktop.desktop")
    }

    pub fn is_enabled() -> bool {
        desktop_path().exists()
    }

    pub fn set_enabled(enabled: bool, exe: &Path) -> Result<()> {
        let path = desktop_path();
        if !enabled {
            if path.exists() {
                fs::remove_file(&path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
            }
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let exec = escape_desktop_exec(&exe.display().to_string());
        let content = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Resonance\n\
             Comment=Scrobbling, Now Playing, and Discord Rich Presence for Resonance\n\
             Exec={exec}\n\
             Terminal=false\n\
             Categories=AudioVideo;Audio;\n\
             X-GNOME-Autostart-enabled=true\n"
        );
        fs::write(&path, content)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    fn escape_desktop_exec(path: &str) -> String {
        if path.contains(' ') {
            format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            path.to_string()
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::fs;
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result};

    const LABEL: &str = "pm.env.resonance.desktop";

    fn plist_path() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{LABEL}.plist"))
    }

    pub fn is_enabled() -> bool {
        plist_path().exists()
    }

    pub fn set_enabled(enabled: bool, exe: &Path) -> Result<()> {
        let path = plist_path();
        if !enabled {
            if path.exists() {
                fs::remove_file(&path)
                    .with_context(|| format!("failed to remove {}", path.display()))?;
            }
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let exe_escaped = exe
            .display()
            .to_string()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let content = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n\
             <dict>\n\
                 <key>Label</key>\n\
                 <string>{LABEL}</string>\n\
                 <key>ProgramArguments</key>\n\
                 <array>\n\
                     <string>{exe_escaped}</string>\n\
                 </array>\n\
                 <key>RunAtLoad</key>\n\
                 <true/>\n\
             </dict>\n\
             </plist>\n"
        );
        fs::write(&path, content)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use std::path::Path;
    use std::process::Command;

    use anyhow::{Result, bail};

    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE_NAME: &str = "ResonanceDesktop";

    pub fn is_enabled() -> bool {
        Command::new("reg")
            .args(["query", RUN_KEY, "/v", VALUE_NAME])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn set_enabled(enabled: bool, exe: &Path) -> Result<()> {
        let output = if enabled {
            let quoted = format!("\"{}\"", exe.display());
            Command::new("reg")
                .args([
                    "add", RUN_KEY, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &quoted, "/f",
                ])
                .output()?
        } else {
            Command::new("reg")
                .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
                .output()?
        };
        if !output.status.success() && enabled {
            bail!(
                "failed to update startup registry key: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Ok(())
    }
}
