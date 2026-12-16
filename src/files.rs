use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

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
