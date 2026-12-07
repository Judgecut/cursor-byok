//! Controls the local Cursor desktop process.

use tokio::process::Command;

use crate::{Error, Result};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

pub async fn terminate_cursor() -> Result<()> {
    terminate_platform_cursor().await
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorRestartError {
    NotFound,
    Busy,
    StillRunning,
    Failed,
}

#[cfg(windows)]
pub(super) async fn restart_cursor(
    proxy_url: Option<&str>,
) -> std::result::Result<(), CursorRestartError> {
    let executable = cursor_executable().ok_or(CursorRestartError::NotFound)?;

    if windows_cursor_running()
        .await
        .map_err(|_| CursorRestartError::Failed)?
    {
        kill_windows_cursor()
            .await
            .map_err(|_| CursorRestartError::Failed)?;
        tokio::time::timeout(std::time::Duration::from_secs(25), async {
            while windows_cursor_running()
                .await
                .map_err(|_| CursorRestartError::Failed)?
            {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
            Ok(())
        })
        .await
        .map_err(|_| CursorRestartError::StillRunning)??;
    }

    cursor_command(executable, proxy_url)
        .spawn()
        .map_err(|_| CursorRestartError::Failed)?;
    Ok(())
}

#[cfg(windows)]
fn cursor_command(executable: std::path::PathBuf, proxy_url: Option<&str>) -> Command {
    let mut command = Command::new(executable);
    if let Some(url) = proxy_url {
        // The Beta Agent Host reads these from its inherited environment at startup.
        command.env("HTTP_PROXY", url).env("HTTPS_PROXY", url);
    }
    command
}

#[cfg(windows)]
fn cursor_executable() -> Option<std::path::PathBuf> {
    use std::{env, path::PathBuf};

    let user_install = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|root| root.join("Programs/cursor/Cursor.exe"));
    let system_installs = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|root| PathBuf::from(root).join("cursor/Cursor.exe"));
    let search_path = env::var_os("PATH").unwrap_or_default();
    cursor_on_path(env::split_paths(&search_path)).or_else(|| {
        user_install
            .into_iter()
            .chain(system_installs)
            .find(|path| path.is_absolute() && path.is_file())
    })
}

#[cfg(windows)]
fn cursor_on_path(
    directories: impl Iterator<Item = std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    use std::path::Path;

    directories
        .filter(|path| path.is_absolute())
        .find_map(|directory| {
            let direct = directory.join("Cursor.exe");
            if direct.is_file() {
                return Some(direct);
            }
            let shim = ["bin", "app", "resources"];
            let mut ancestors = directory.ancestors();
            if shim.iter().all(|part| {
                ancestors
                    .next()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name.eq_ignore_ascii_case(std::ffi::OsStr::new(part)))
            }) {
                return ancestors
                    .next()
                    .map(|root| root.join("Cursor.exe"))
                    .filter(|path| path.is_file());
            }
            None
        })
}

#[cfg(target_os = "macos")]
async fn terminate_platform_cursor() -> Result<()> {
    terminate_unix_process("Cursor").await
}

#[cfg(target_os = "linux")]
async fn terminate_platform_cursor() -> Result<()> {
    terminate_unix_process("cursor").await?;
    terminate_unix_process("Cursor").await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn terminate_unix_process(name: &str) -> Result<()> {
    let running = Command::new("pgrep").args(["-x", name]).status().await?;
    if !running.success() {
        return match running.code() {
            Some(1) => Ok(()),
            _ => Err(Error::Config(format!(
                "failed to inspect the {name} process"
            ))),
        };
    }
    let terminated = Command::new("pkill").args(["-x", name]).status().await?;
    if terminated.success() || terminated.code() == Some(1) {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "failed to terminate the {name} process"
        )))
    }
}

#[cfg(target_os = "windows")]
async fn windows_cursor_running() -> Result<bool> {
    let mut list = Command::new("tasklist");
    hide_console(&mut list);
    let processes = list
        .args(["/FI", "IMAGENAME eq Cursor.exe", "/NH", "/FO", "CSV"])
        .output()
        .await?;
    if !processes.status.success() {
        return Err(Error::Config(
            "failed to inspect the Cursor.exe process".into(),
        ));
    }
    Ok(String::from_utf8_lossy(&processes.stdout)
        .lines()
        .any(|line| {
            line.split_once(',')
                .is_some_and(|(name, _)| name.trim_matches('"').eq_ignore_ascii_case("Cursor.exe"))
        }))
}

#[cfg(target_os = "windows")]
async fn terminate_platform_cursor() -> Result<()> {
    if !windows_cursor_running().await? {
        return Ok(());
    }
    kill_windows_cursor().await
}

#[cfg(target_os = "windows")]
async fn kill_windows_cursor() -> Result<()> {
    let mut kill = Command::new("taskkill");
    hide_console(&mut kill);
    let terminated = kill
        .args(["/F", "/T", "/IM", "Cursor.exe"])
        .status()
        .await?;
    if terminated.success() || !windows_cursor_running().await? {
        Ok(())
    } else {
        Err(Error::Config(
            "failed to terminate the Cursor.exe process".into(),
        ))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
async fn terminate_platform_cursor() -> Result<()> {
    Err(Error::Config(format!(
        "terminating Cursor is unsupported on {}",
        std::env::consts::OS
    )))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn cursor_launch_sets_proxy_variables_only_when_takeover_has_a_listener() {
        let proxy_url = "http://127.0.0.1:49152";
        let managed = cursor_command("Cursor.exe".into(), Some(proxy_url));
        let standalone = cursor_command("Cursor.exe".into(), None);
        let managed_environment = managed.as_std().get_envs().collect::<Vec<_>>();
        let expected = Some(std::ffi::OsStr::new(proxy_url));
        assert_eq!(managed_environment.len(), 2);
        assert!(managed_environment.contains(&(std::ffi::OsStr::new("HTTP_PROXY"), expected)));
        assert!(managed_environment.contains(&(std::ffi::OsStr::new("HTTPS_PROXY"), expected)));
        assert_eq!(standalone.as_std().get_envs().count(), 0);
    }

    #[test]
    fn finds_cursor_from_its_cli_directory() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("Cursor.exe");
        let cli_directory = directory.path().join("resources/app/bin");
        std::fs::create_dir_all(&cli_directory).unwrap();
        assert!(cursor_on_path([cli_directory.clone()].into_iter()).is_none());
        std::fs::write(&executable, []).unwrap();
        assert_eq!(
            cursor_on_path([cli_directory].into_iter()),
            Some(executable)
        );
    }
}
