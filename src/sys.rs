use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = git_output(command("git").current_dir(dir).args(args))?;
    Ok(String::from_utf8_lossy(&output).trim_end().to_owned())
}

pub fn git_root(dir: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"])?))
}

/// Runs a prepared Git command and returns what it printed.
pub fn git_output(cmd: &mut Command) -> Result<Vec<u8>> {
    let result = cmd.output().context("无法启动 Git")?;
    ensure!(
        result.status.success(),
        "git {}: {}",
        cmd.get_args().next().unwrap_or_default().display(),
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}

/// The `weft-cli` that sits next to the running program.
pub fn cli_exe() -> Result<PathBuf> {
    Ok(std::env::current_exe()?
        .with_file_name(format!("weft-cli{}", std::env::consts::EXE_SUFFIX)))
}

/// Where Weft keeps its own data: the run library, window settings, recent
/// projects and the window command channel. `WEFT_FLOW_HOME` moves all of it.
pub fn data_dir() -> Result<PathBuf> {
    match std::env::var_os("WEFT_FLOW_HOME").filter(|home| !home.is_empty()) {
        Some(home) => Ok(std::path::absolute(home)?),
        None => install_dir(),
    }
}

/// Where the official CLIs were installed, which `WEFT_FLOW_HOME` leaves alone.
pub fn runtime_dir() -> Result<PathBuf> {
    Ok(install_dir()?.join("runtime"))
}

fn install_dir() -> Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .context("找不到本地数据目录")?
        .data_local_dir()
        .join("Weft"))
}

pub fn create_worktree(repo: &Path, dir: &Path, base: &str) -> Result<()> {
    fs::create_dir_all(dir.parent().context("无工作目录")?)?;
    git(
        repo,
        &[
            "worktree",
            "add",
            "--detach",
            dir.to_str().context("路径编码错误")?,
            base,
        ],
    )?;
    Ok(())
}
