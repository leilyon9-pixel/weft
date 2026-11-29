use super::{Record, process, short};
use crate::{files, project::command};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

const DRIVER: &str = include_str!("export_blender.py");

pub(super) fn executable(override_path: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(path) =
        override_path.or_else(|| std::env::var_os("PINODE_BLENDER").map(PathBuf::from))
    {
        ensure!(
            path.is_absolute() && path.is_file(),
            "Blender 程序需为本机可执行文件的完整路径"
        );
        return Ok(path);
    }
    #[cfg(windows)]
    {
        if let Some(program_files) = std::env::var_os("ProgramFiles") {
            let installed = PathBuf::from(program_files).join("Blender Foundation");
            if let Ok(entries) = fs::read_dir(installed) {
                let found = entries
                    .filter_map(|item| {
                        let entry = item.ok()?;
                        let name = entry.file_name();
                        let version = name
                            .to_str()?
                            .strip_prefix("Blender ")?
                            .split('.')
                            .map(str::parse::<u32>)
                            .collect::<std::result::Result<Vec<_>, _>>()
                            .ok()?;
                        let exe = entry.path().join("blender.exe");
                        exe.is_file().then_some((version, exe))
                    })
                    .max();
                if let Some((_, path)) = found {
                    return Ok(path);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let app = PathBuf::from("/Applications/Blender.app/Contents/MacOS/Blender");
        if app.is_file() {
            return Ok(app);
        }
    }
    Ok(PathBuf::from(if cfg!(windows) {
        "blender.exe"
    } else {
        "blender"
    }))
}

fn extension(path: &str, expected: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case(expected))
}

fn validate_glb(path: &Path) -> Result<()> {
    let mut file = fs::File::open(path).context("Blender 未生成 GLB 文件")?;
    let mut header = [0; 12];
    file.read_exact(&mut header).context("GLB 文件不完整")?;
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    let length = u32::from_le_bytes(header[8..12].try_into().unwrap()) as u64;
    ensure!(
        &header[..4] == b"glTF" && version == 2 && length >= 20 && length == file.metadata()?.len(),
        "Blender 输出无效的 GLB 2.0"
    );
    Ok(())
}

pub(super) fn export(
    worktree: &Path,
    results: &Path,
    program: Option<PathBuf>,
    source: &str,
    output: &str,
    cancel: &AtomicBool,
    record: &mut Record,
) -> Result<String> {
    ensure!(extension(source, "blend"), "请选择工作副本中的 .blend 文件");
    ensure!(extension(output, "glb"), "导出路径需以 .glb 结尾");
    record.source("源场景", source);
    record.source("导出路径", output);
    let input = files::target(worktree, source)?;
    ensure!(input.is_file(), "在本轮工作副本中找不到 {source}");
    let target = files::target(worktree, output)?;
    ensure!(!target.exists(), "导出路径已有文件，请指定新的 .glb 路径");
    let blender = executable(program)?;
    record.source("Blender 程序", blender.to_string_lossy());

    let stage = tempfile::tempdir_in(results)?;
    let stage_path = stage.path();
    let script = stage_path.join("pinode_export.py");
    let staged_asset = stage_path.join("asset.glb");
    let preview = results.join("preview.png");
    fs::write(&script, DRIVER)?;
    let mut cmd = command(&blender);
    cmd.args(["--factory-startup", "--disable-autoexec", "--background"])
        // Native Blender recognizes ordinary absolute Windows paths, including spaces.
        .arg(std::path::absolute(worktree)?.join(source))
        .args(["--python-exit-code", "7", "--python"])
        .arg(&script)
        .arg("--")
        .arg(&staged_asset)
        .arg(stage_path.join("preview.png"));
    let timeout = Duration::from_secs(180);
    let deadline = Instant::now() + timeout;
    let details = process::run(cmd, worktree, cancel, timeout)?;
    let metadata = String::from_utf8_lossy(&details)
        .lines()
        .find_map(|line| line.strip_prefix("PINODE_RESULT "))
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .context("无法确认 Blender 导出结果")?;
    validate_glb(&staged_asset)?;
    if let Some(version) = metadata["version"].as_str() {
        record.source("Blender 版本", version);
    }
    if let Some(scene) = metadata["scene"].as_str() {
        record.source("场景名称", short(scene, 150));
    }

    let target = files::target(worktree, output)?;
    let mut staged = tempfile::NamedTempFile::new_in(target.parent().context("找不到导出目录")?)?;
    let mut asset = fs::File::open(&staged_asset)?;
    loop {
        process::check(cancel, deadline)?;
        if io::copy(&mut (&mut asset).take(4 * 1024 * 1024), &mut staged)? == 0 {
            break;
        }
    }
    staged
        .persist_noclobber(&target)
        .context("保存 GLB 文件失败")?;
    record.add_file("GLB 资产", output, true);
    let preview_ready =
        metadata["preview"] == true && fs::rename(stage_path.join("preview.png"), &preview).is_ok();
    if preview_ready {
        record.add_file("资产预览", "preview.png", false);
    }
    let bytes = fs::metadata(&target)?.len();
    if preview_ready {
        Ok(format!("已导出 {output}（{bytes} 字节），并生成资产预览。"))
    } else {
        let reason = metadata["preview_error"]
            .as_str()
            .unwrap_or("预览文件保存失败");
        Ok(format!(
            "已导出 {output}（{bytes} 字节）。预览未生成。{}",
            short(reason, 250)
        ))
    }
}
