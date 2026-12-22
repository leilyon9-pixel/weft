//! Weft's own stdio MCP server for official CLI nodes (`weft-cli node-tools CONFIG`).
//! It runs the workflow's named commands exactly as declared and, for CLIs
//! without a confined read tool (Codex with its shell disabled), reads files
//! inside the allowed roots. Every refusal is appended to `denied`.

use crate::{
    runner::{Limit, run_logged, subscription_env},
    sys::command,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Same budget the Pi extension uses for command output shown to the model.
const OUTPUT_LIMIT: usize = 20000;
const READ_LINES: usize = 2000;
const SEARCH_HITS: usize = 200;
const SEARCH_FILE_BYTES: u64 = 1 << 20;

#[derive(Serialize, Deserialize)]
pub(crate) struct Config {
    pub product: PathBuf,
    /// Fully expanded argv per declared command name.
    pub commands: BTreeMap<String, Vec<String>>,
    /// Workflow environment overrides for the commands.
    pub env: BTreeMap<String, String>,
    pub logs: PathBuf,
    pub denied: PathBuf,
    /// Offer `read_file`, `list_dir` and `search`.
    pub read: bool,
    /// Files or directories outside the product that may be read.
    pub readable: Vec<PathBuf>,
    /// Files inside the product the agent must not read.
    pub protected: Vec<Protected>,
}

/// A protected file and the digest of its content when the step began.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Protected {
    pub path: PathBuf,
    pub digest: u64,
}

/// Content digest shared by the engine and node-tools (the same binary).
pub(crate) fn digest(bytes: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

/// Serves MCP over stdin/stdout until the client closes stdin.
pub fn serve(config: &Path) -> Result<()> {
    let config: Config = serde_json::from_slice(&fs::read(config)?).context("工具配置格式错误")?;
    let server = Server::new(config)?;
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = server.handle(&message) {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

struct Server {
    config: Config,
    product: PathBuf,
    readable: Vec<PathBuf>,
    protected: Vec<PathBuf>,
}

impl Server {
    fn new(config: Config) -> Result<Self> {
        Ok(Self {
            product: real(&config.product),
            readable: config.readable.iter().map(|p| real(p)).collect(),
            protected: config.protected.iter().map(|p| real(&p.path)).collect(),
            config,
        })
    }

    /// Refuses to read anything once a protected file was changed, deleted or
    /// moved, so its content cannot be read back from a new place.
    fn check_protected(&self, tool: &str) -> Result<()> {
        for file in &self.config.protected {
            if fs::read(&file.path).map(|bytes| digest(&bytes)).ok() != Some(file.digest) {
                let rel = self.relative(&file.path);
                return Err(self.deny(format!("{tool} 被拒：工作流控制文件 {rel} 被改动或移走")));
            }
        }
        Ok(())
    }

    fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id")?.clone();
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(json!({
                "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "weft", "version": env!("CARGO_PKG_VERSION")},
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": self.tools()})),
            "tools/call" => Ok(self.call(&message["params"])),
            _ => Err(json!({"code": -32601, "message": "method not found"})),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        })
    }

    fn tools(&self) -> Vec<Value> {
        let mut tools = Vec::new();
        if !self.config.commands.is_empty() {
            tools.push(json!({
                "name": "run_command",
                "description": "在产品目录运行一条预先定义的命令，返回退出码和输出。",
                "inputSchema": {
                    "type": "object",
                    "properties": {"name": {"type": "string", "enum": self.config.commands.keys().collect::<Vec<_>>()}},
                    "required": ["name"],
                    "additionalProperties": false,
                },
            }));
        }
        if self.config.read {
            tools.push(json!({
                "name": "read_file",
                "description": "读取文本文件，返回带行号的内容。offset 为起始行（从 1 开始），limit 为行数。",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "offset": {"type": "integer", "minimum": 1},
                        "limit": {"type": "integer", "minimum": 1},
                    },
                    "required": ["path"],
                    "additionalProperties": false,
                },
            }));
            tools.push(json!({
                "name": "list_dir",
                "description": "列出目录内容，子目录以 / 结尾。path 省略时为产品目录。",
                "inputSchema": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "additionalProperties": false,
                },
            }));
            tools.push(json!({
                "name": "search",
                "description": "在目录下递归查找包含 text（区分大小写的字面文本）的行，返回 路径:行号: 内容。path 省略时为产品目录。",
                "inputSchema": {
                    "type": "object",
                    "properties": {"text": {"type": "string"}, "path": {"type": "string"}},
                    "required": ["text"],
                    "additionalProperties": false,
                },
            }));
        }
        tools
    }

    fn call(&self, params: &Value) -> Value {
        let args = &params["arguments"];
        let result = match params["name"].as_str().unwrap_or_default() {
            "run_command" if !self.config.commands.is_empty() => self.run_command(args),
            "read_file" if self.config.read => self.read_file(args),
            "list_dir" if self.config.read => self.list_dir(args),
            "search" if self.config.read => self.search(args),
            other => Err(self.deny(format!("未授权的工具 {other}"))),
        };
        match result {
            Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
            Err(error) => {
                json!({"content": [{"type": "text", "text": format!("{error:#}")}], "isError": true})
            }
        }
    }

    /// Records a refusal and returns it as the tool error.
    fn deny(&self, reason: String) -> anyhow::Error {
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.config.denied)
        {
            let _ = writeln!(file, "{}", Value::String(reason.clone()));
        }
        anyhow::anyhow!("WEFT_DENIED {reason}")
    }

    fn run_command(&self, args: &Value) -> Result<String> {
        let name = args["name"].as_str().unwrap_or_default();
        let Some(argv) = self.config.commands.get(name) else {
            return Err(self.deny(format!("未声明的命令 {name}")));
        };
        fs::create_dir_all(&self.config.logs)?;
        let runs = fs::read_dir(&self.config.logs)?.count() + 1;
        let log = self.config.logs.join(format!("{runs}-{name}.txt"));
        let file = fs::File::create(&log)?;
        let mut cmd = command(&argv[0]);
        subscription_env(cmd.args(&argv[1..]).envs(&self.config.env));
        // The CLI process tree, this server included, is ended by Weft on stop
        // or timeout, so the command itself needs no separate limit.
        let limit = Limit {
            cancel: Default::default(),
            timeout: Duration::MAX,
        };
        let status = run_logged(cmd, &self.config.product, &file, &limit)?;
        let output = fs::read_to_string(&log).unwrap_or_default();
        let shown = if output.len() > OUTPUT_LIMIT {
            let mut start = output.len() - OUTPUT_LIMIT;
            while !output.is_char_boundary(start) {
                start += 1;
            }
            format!("（只显示结尾，完整输出在 {}）\n{}", log.display(), &output[start..])
        } else {
            output
        };
        let code = status.code().unwrap_or(-1);
        ensure!(status.success(), "退出码 {code}\n{shown}");
        Ok(format!("退出码 {code}\n{shown}"))
    }

    /// Resolves a requested path and checks it may be read.
    fn readable(&self, tool: &str, raw: Option<&str>) -> Result<PathBuf> {
        self.check_protected(tool)?;
        let raw = raw.unwrap_or(".");
        let path = real(&self.product.join(raw));
        let allowed = path.starts_with(&self.product)
            || self.readable.iter().any(|root| path.starts_with(root));
        if !allowed {
            return Err(self.deny(format!("{tool} 越出可读范围 {raw}")));
        }
        if self.protected.contains(&path) {
            return Err(self.deny(format!("隔离限制：禁止读取工作流控制文件 {raw}")));
        }
        Ok(path)
    }

    fn read_file(&self, args: &Value) -> Result<String> {
        let path = self.readable("read_file", args["path"].as_str())?;
        let text = fs::read_to_string(&path)
            .with_context(|| format!("无法读取 {}", path.display()))?;
        let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
        let limit = args["limit"].as_u64().map_or(READ_LINES, |n| n as usize);
        let mut out = String::new();
        for (index, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
            out.push_str(&format!("{}\t{line}\n", index + 1));
        }
        Ok(out)
    }

    fn list_dir(&self, args: &Value) -> Result<String> {
        let dir = self.readable("list_dir", args["path"].as_str())?;
        let mut names = Vec::new();
        for entry in fs::read_dir(&dir).with_context(|| format!("无法列出 {}", dir.display()))? {
            let entry = entry?;
            if self.protected.contains(&real(&entry.path())) {
                continue;
            }
            let mut name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() {
                name.push('/');
            }
            names.push(name);
        }
        names.sort();
        Ok(names.join("\n"))
    }

    fn search(&self, args: &Value) -> Result<String> {
        let text = args["text"].as_str().unwrap_or_default();
        if text.is_empty() {
            bail!("text 不能为空");
        }
        let root = self.readable("search", args["path"].as_str())?;
        let mut hits = Vec::new();
        let mut skipped = Vec::new();
        self.walk(&root, &mut |path| {
            let Ok(meta) = fs::metadata(path) else { return };
            if meta.len() > SEARCH_FILE_BYTES {
                return;
            }
            let Ok(content) = fs::read_to_string(path) else { return };
            if self.protected.contains(&real(path)) {
                if content.contains(text) {
                    skipped.push(self.relative(path));
                }
                return;
            }
            for (index, line) in content.lines().enumerate() {
                if hits.len() < SEARCH_HITS && line.contains(text) {
                    hits.push(format!("{}:{}: {}", self.relative(path), index + 1, line.trim_end()));
                }
            }
        })?;
        for path in skipped {
            let _ = self.deny(format!("隔离限制：search 跳过了工作流控制文件 {path}"));
        }
        Ok(if hits.is_empty() {
            "没有匹配".into()
        } else {
            hits.join("\n")
        })
    }

    fn walk(&self, path: &Path, visit: &mut dyn FnMut(&Path)) -> Result<()> {
        if path.is_file() {
            visit(path);
            return Ok(());
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                if entry.file_name() != ".git" {
                    self.walk(&entry.path(), visit)?;
                }
            } else if kind.is_file() {
                visit(&entry.path());
            }
        }
        Ok(())
    }

    fn relative(&self, path: &Path) -> String {
        let path = real(path);
        path.strip_prefix(&self.product)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

/// Resolves links in the existing part of a path, so a new file is judged by
/// the directory it would really land in. Drops Windows' `\\?\` prefix.
pub(crate) fn real(path: &Path) -> PathBuf {
    let resolved = match fs::canonicalize(path) {
        Ok(path) => path,
        Err(_) => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if parent != path => real(parent).join(name),
            _ => return path.to_path_buf(),
        },
    };
    let text = resolved.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => resolved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(dir: &Path, read: bool) -> Result<Server> {
        let product = dir.join("product");
        fs::create_dir_all(product.join("workflows/w/nodes"))?;
        fs::write(product.join("a.txt"), "alpha\nneedle here\n")?;
        fs::write(product.join("workflows/w/nodes/other.md"), "needle secret")?;
        fs::write(dir.join("outside.txt"), "needle outside")?;
        Server::new(Config {
            product: product.clone(),
            commands: BTreeMap::new(),
            env: BTreeMap::new(),
            logs: dir.join("logs"),
            denied: dir.join("denied.jsonl"),
            read,
            readable: vec![],
            protected: vec![Protected {
                path: product.join("workflows/w/nodes/other.md"),
                digest: digest(b"needle secret"),
            }],
        })
    }

    #[test]
    fn nothing_is_readable_after_a_protected_file_was_updated_deleted_or_moved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = server(dir.path(), true)?;
        let protected = dir.path().join("product/workflows/w/nodes/other.md");
        let moved = dir.path().join("product/leak.md");
        let cases: [&dyn Fn() -> std::io::Result<()>; 3] = [
            &|| fs::write(&protected, "needle changed"),
            &|| fs::remove_file(&protected),
            &|| fs::rename(&protected, &moved),
        ];
        for tamper in cases {
            fs::write(&protected, "needle secret")?;
            let _ = fs::remove_file(&moved);
            tamper()?;
            for (tool, args) in [
                ("read_file", json!({"path": "leak.md"})),
                ("read_file", json!({"path": "a.txt"})),
                ("search", json!({"text": "needle"})),
                ("list_dir", json!({})),
            ] {
                let (error, text) = call(&server, tool, args);
                assert!(error && text.contains("被改动或移走") && !text.contains("secret"), "{text}");
            }
        }
        Ok(())
    }

    fn call(server: &Server, name: &str, args: Value) -> (bool, String) {
        let result = server.call(&json!({"name": name, "arguments": args}));
        (
            result["isError"] == true,
            result["content"][0]["text"].as_str().unwrap_or_default().to_owned(),
        )
    }

    #[test]
    fn reads_inside_the_product_but_not_protected_or_outside_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = server(dir.path(), true)?;
        let (error, text) = call(&server, "read_file", json!({"path": "a.txt"}));
        assert!(!error && text.contains("2\tneedle here"), "{text}");
        let (error, text) = call(&server, "read_file", json!({"path": "workflows/w/nodes/other.md"}));
        assert!(error && text.starts_with("WEFT_DENIED"), "{text}");
        let (error, _) = call(&server, "read_file", json!({"path": "../outside.txt"}));
        assert!(error);
        let (_, text) = call(&server, "list_dir", json!({"path": "workflows/w/nodes"}));
        assert!(!text.contains("other.md"), "{text}");
        let (_, text) = call(&server, "search", json!({"text": "needle"}));
        assert!(text.contains("a.txt:2") && !text.contains("secret"), "{text}");
        let denied = fs::read_to_string(dir.path().join("denied.jsonl"))?;
        assert_eq!(denied.lines().count(), 3, "{denied}");
        Ok(())
    }

    #[test]
    fn read_tools_are_absent_unless_enabled() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let server = server(dir.path(), false)?;
        assert!(server.tools().is_empty());
        let (error, text) = call(&server, "read_file", json!({"path": "a.txt"}));
        assert!(error && text.contains("未授权的工具"), "{text}");
        Ok(())
    }
}
