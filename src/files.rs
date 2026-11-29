use crate::project::git;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn spec() -> Value {
    json!({"type":"function","name":"pinode_files","deferLoading":false,
    "description":"Access the current PiNode worktree. list lists tracked files, read reads a tracked UTF-8 file, replace substitutes one exact unique string in it, create creates a new file in an existing directory. Paths are relative. Prefer this tool for project files.",
    "inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["list","read","replace","create"]},"path":{"type":"string"},"old":{"type":"string"},"text":{"type":"string"}},"required":["action"],"additionalProperties":false}})
}
pub(crate) fn target(dir: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && !name.contains(['\\', ':', '*', '?'])
            && name.split('/').all(|s| {
                let stem = s.split('.').next().unwrap_or("").to_uppercase();
                !s.is_empty()
                    && s != "."
                    && s != ".."
                    && !s.eq_ignore_ascii_case(".git")
                    && !s.ends_with([' ', '.'])
                    && !matches!(
                        stem.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                    )
                    && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                        && stem.len() == 4
                        && stem.as_bytes()[3].is_ascii_digit())
            }),
        "需要工作副本中的普通相对路径，目录用 / 分隔"
    );
    let root = dir.canonicalize()?;
    let mut file = root.clone();
    for part in name.split('/') {
        file.push(part);
        if let Ok(meta) = fs::symlink_metadata(&file) {
            ensure!(!meta.is_symlink(), "不支持符号链接");
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(meta.file_attributes() & 0x400 == 0, "不支持重解析点");
            }
        }
    }
    ensure!(
        file.parent()
            .context("缺少目录")?
            .canonicalize()?
            .starts_with(&root),
        "目录超出工作副本"
    );
    Ok(file)
}
pub fn run(dir: &Path, args: &Value) -> Result<String> {
    let action = args["action"].as_str().context("缺少操作")?;
    if action == "list" {
        return Ok(git(dir, &["ls-files"])?
            .lines()
            .take(1500)
            .collect::<Vec<_>>()
            .join("\n"));
    }
    let name = args["path"].as_str().context("缺少路径")?;
    let path = target(dir, name)?;
    if action == "create" {
        let text = args["text"].as_str().context("缺少文件内容")?;
        ensure!(text.len() <= 1024 * 1024, "单文件上限为 1 MiB");
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        file.write_all(text.as_bytes())?;
        file.persist_noclobber(&path)?;
        return Ok("已创建".into());
    }
    let entry = git(
        dir,
        &["--literal-pathspecs", "ls-files", "--stage", "--", name],
    )?;
    // Files created earlier in this turn may also be read and edited.
    ensure!(
        entry.is_empty() || entry.starts_with("100644 ") || entry.starts_with("100755 "),
        "仅支持普通文件"
    );
    ensure!(
        fs::metadata(&path)?.is_file() && fs::metadata(&path)?.len() <= 1024 * 1024,
        "需要 1 MiB 以内的文本文件"
    );
    let text = fs::read_to_string(&path)?;
    if action == "read" {
        return Ok(text);
    }
    if action != "replace" {
        bail!("未知文件操作")
    }
    let old = args["old"].as_str().context("缺少原文")?;
    let new = args["text"].as_str().context("缺少新内容")?;
    ensure!(
        !old.is_empty() && text.matches(old).count() == 1,
        "原文应恰好匹配一次，请重新读取文件"
    );
    let replaced = text.replacen(old, new, 1);
    ensure!(replaced.len() <= 1024 * 1024, "修改后超过 1 MiB");
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    file.write_all(replaced.as_bytes())?;
    file.as_file()
        .set_permissions(fs::metadata(&path)?.permissions())?;
    file.persist(&path)?;
    Ok("已修改".into())
}
