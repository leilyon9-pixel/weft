mod blender;
mod mcp;
mod process;
#[cfg(test)]
mod tests;

use crate::project::command;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool, mpsc::Sender},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

const DATA_LIMIT: usize = 1024 * 1024;

pub enum Invocation {
    WebRead {
        url: Url,
    },
    Mcp {
        program: String,
        args: Vec<String>,
        name: Option<String>,
        arguments: Value,
    },
    Blender {
        program: Option<PathBuf>,
        source: String,
        output: String,
    },
}

#[derive(Deserialize, Serialize)]
pub struct Record {
    pub title: String,
    pub ok: bool,
    pub summary: String,
    pub provenance: Vec<(String, String)>,
    pub files: Vec<OutputFile>,
    pub timestamp: u64,
}

#[derive(Deserialize, Serialize)]
pub struct OutputFile {
    pub label: String,
    pub path: String,
    pub in_worktree: bool,
}

impl OutputFile {
    pub fn resolve(&self, worktree: &Path, results: &Path) -> Result<PathBuf> {
        let root = if self.in_worktree { worktree } else { results };
        let path = crate::files::target(root, &self.path)?;
        ensure!(path.is_file(), "找不到产物 {}", self.path);
        Ok(path)
    }
}

impl Record {
    fn add_file(&mut self, label: &str, path: &str, in_worktree: bool) {
        self.files.push(OutputFile {
            label: label.into(),
            path: path.into(),
            in_worktree,
        });
    }

    fn source(&mut self, label: &str, value: impl Into<String>) {
        self.provenance.push((label.into(), value.into()));
    }

    pub fn load(results: &Path) -> Result<Option<Self>> {
        if !results.try_exists()? {
            return Ok(None);
        }
        verify_directory(results)?;
        let path = crate::files::target(results, "result.json")?;
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let bytes = process::read_limit(file, DATA_LIMIT)?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    fn write(&self, dir: &Path) -> Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.persist_noclobber(dir.join("result.json"))?;
        Ok(())
    }
}

pub fn results_dir(worktree: &Path) -> Result<PathBuf> {
    Ok(worktree
        .parent()
        .context("找不到本轮工作副本的上级目录")?
        .join("tool-results")
        .join(worktree.file_name().context("缺少本轮工作副本名称")?))
}

pub fn records(worktree: &Path) -> Result<Vec<(PathBuf, Record)>> {
    let root = results_dir(worktree)?;
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    verify_directory(root.parent().context("缺少工具结果的上级目录")?)?;
    if let Some(record) = Record::load(&root)? {
        return Ok(vec![(root, record)]);
    }
    let mut folders = fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    folders.sort_unstable_by_key(|folder| folder.file_name());
    let mut records = Vec::new();
    for folder in folders {
        if !folder.file_type()?.is_dir()
            || !folder.file_name().to_string_lossy().starts_with("call-")
        {
            continue;
        }
        let path = folder.path();
        if let Some(record) = Record::load(&path)? {
            records.push((path, record));
        }
    }
    Ok(records)
}

pub(super) fn ensure_directory(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("创建目录失败 {}", path.display()));
        }
    }
    verify_directory(path)
}

fn verify_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !metadata.is_symlink(),
        "工具结果目录无效"
    );
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "工具结果目录不能是重解析点"
        );
    }
    Ok(())
}

impl Invocation {
    pub fn web(url: &str) -> Result<Self> {
        let url = Url::parse(url.trim()).context("请填写完整的网页地址")?;
        validate_url(&url)?;
        Ok(Self::WebRead { url })
    }

    pub fn title(&self) -> String {
        match self {
            Self::WebRead { url } => format!("读取网页 {}", short(url.as_str(), 220)),
            Self::Mcp {
                name: Some(name), ..
            } => format!("调用 MCP 工具 {name}"),
            Self::Mcp { .. } => "列出 MCP 工具".into(),
            Self::Blender { source, output, .. } => format!("Blender 导出 {source} → {output}"),
        }
    }

    pub fn run(
        self,
        worktree: &Path,
        cancel: Arc<AtomicBool>,
        live: &Sender<String>,
    ) -> Result<String> {
        let results = results_dir(worktree)?;
        self.run_at(worktree, &results, cancel, live)
    }

    pub fn run_at(
        self,
        worktree: &Path,
        results: &Path,
        cancel: Arc<AtomicBool>,
        live: &Sender<String>,
    ) -> Result<String> {
        let parent = results.parent().context("找不到工具结果上级目录")?;
        ensure_directory(parent)?;
        // Reserve the record directory before starting the operation. Each call owns its own directory.
        fs::create_dir(results).context("无法创建新的工具结果目录")?;
        let title = self.title();
        let mut record = Record {
            title: title.clone(),
            ok: false,
            summary: String::new(),
            provenance: Vec::new(),
            files: Vec::new(),
            timestamp: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        };
        let _ = live.send(title);
        let result = match self {
            Self::WebRead { url } => web_read(worktree, results, &url, &cancel, &mut record),
            Self::Mcp {
                program,
                args,
                name,
                arguments,
            } => mcp::Request {
                program,
                args,
                name,
                arguments,
            }
            .run(worktree, results, cancel, &mut record),
            Self::Blender {
                program,
                source,
                output,
            } => blender::export(
                worktree,
                results,
                program,
                &source,
                &output,
                &cancel,
                &mut record,
            ),
        };
        record.ok = result.is_ok();
        record.summary = match &result {
            Ok(summary) => summary.clone(),
            Err(error) => format!("{error:#}"),
        };
        record.write(results)?;
        let _ = live.send(format!(
            "{} · {}",
            record.title,
            if record.ok { "完成" } else { "失败" }
        ));
        result
    }
}

fn short(text: &str, size: usize) -> String {
    let mut chars = text.trim().chars();
    let excerpt: String = chars.by_ref().take(size).collect();
    if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    }
}

fn validate_url(url: &Url) -> Result<()> {
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
        "仅支持 HTTP 和 HTTPS 网页"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "地址中不能包含登录凭据"
    );
    ensure!(url.as_str().len() <= 4096, "网页地址过长");
    Ok(())
}

fn web_read(
    worktree: &Path,
    results: &Path,
    url: &Url,
    cancel: &AtomicBool,
    record: &mut Record,
) -> Result<String> {
    validate_url(url)?;
    record.source("请求网址", url.as_str());
    let body = tempfile::NamedTempFile::new_in(results)?.into_temp_path();
    let mut curl = command(if cfg!(windows) { "curl.exe" } else { "curl" });
    curl.args([
        "-q",
        "--silent",
        "--show-error",
        "--fail",
        "--globoff",
        "--location",
        "--max-redirs",
        "5",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--connect-timeout",
        "12",
        "--max-time",
        "25",
        "--max-filesize",
        "1048576",
        "--write-out",
        "%{http_code}\n%{url_effective}\n%{content_type}",
        "--output",
    ])
    .arg(body.as_os_str())
    .arg("--url")
    .arg(url.as_str());
    let metadata = process::run(curl, worktree, cancel, Duration::from_secs(30))?;
    let metadata = String::from_utf8(metadata)?;
    let mut fields = metadata.lines();
    let status = fields.next().unwrap_or_default();
    let location = fields.next().unwrap_or_default();
    let kind = fields.next().unwrap_or_default();
    let effective_url = Url::parse(location).context("网页读取未返回实际地址")?;
    validate_url(&effective_url)?;
    record.source("实际网址", effective_url.as_str());
    record.source("HTTP 状态", status);
    if !kind.is_empty() {
        record.source("内容类型", kind);
    }
    let bytes = process::read_limit(fs::File::open(&body)?, DATA_LIMIT)?;
    let mime = kind
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let text = match mime.as_str() {
        "text/html" | "application/xhtml+xml" => {
            html2text::from_read(bytes.as_slice(), 100).context("提取网页正文失败")?
        }
        "" | "application/json" | "application/xml" | "application/javascript" => {
            String::from_utf8(bytes).context("页面未使用 UTF-8 文本编码")?
        }
        _ if mime.starts_with("text/") || mime.ends_with("+json") || mime.ends_with("+xml") => {
            String::from_utf8(bytes).context("页面未使用 UTF-8 文本编码")?
        }
        _ => bail!("此网址返回 {kind}，网页读取支持文本页面"),
    };
    let text = if text.len() > DATA_LIMIT {
        short(&text, DATA_LIMIT / 4)
    } else {
        text
    };
    let mut file = tempfile::NamedTempFile::new_in(results)?;
    file.write_all(text.as_bytes())?;
    file.persist_noclobber(results.join("web.txt"))?;
    record.add_file("网页正文", "web.txt", false);
    Ok(format!(
        "HTTP {status} · {effective_url}\n\n网页正文摘录\n{}",
        short(&text, 1400)
    ))
}

fn save_json(results: &Path, name: &str, body: &Value) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(results)?;
    serde_json::to_writer(file.as_file(), body)?;
    file.persist_noclobber(results.join(name))?;
    Ok(())
}
