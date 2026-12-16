use super::{Graph, Module};
use crate::project::{command, git};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::Read,
    path::Path,
};

const MAX_MODULES: usize = 24;
const MAX_FILES: usize = 4_000;
const MAX_BYTES: usize = 32 * 1024 * 1024;

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
}
fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
fn short(s: &str) -> String {
    s.trim().chars().take(165).collect()
}

fn priority(name: &str) -> Option<u8> {
    let lower = name.to_lowercase();
    if lower.split('/').any(|p| {
        p.starts_with('.')
            || matches!(
                p,
                "target"
                    | "vendor"
                    | "node_modules"
                    | "build"
                    | "dist"
                    | "obj"
                    | "library"
                    | "temp"
                    | "thirdparty"
                    | "third_party"
                    | "tests"
                    | "test"
                    | "__tests__"
                    | "generated"
                    | "plugins"
                    | "discuss"
                    | "coverage"
                    | "out"
                    | "external"
                    | "cache"
                    | "__pycache__"
            )
    }) {
        return None;
    }
    let file = lower.rsplit('/').next()?;
    if matches!(
        file,
        "assemblyinfo.cs" | "vite.config.ts" | "vite.config.js"
    ) || file.starts_with("test_")
        || file.contains(".test.")
        || file.contains(".spec.")
        || file.contains(".min.")
        || file.ends_with("tests.rs")
        || file.ends_with("_test.go")
        || file.ends_with("_test.py")
        || file.ends_with(".g.cs")
    {
        return None;
    }
    match file.rsplit_once('.')?.1 {
        "md" | "mdx" | "rst" | "txt" | "adoc" => {
            if ["architecture", "design", "设计", "架构", "模块"]
                .iter()
                .any(|s| lower.contains(s))
            {
                Some(0)
            } else if file.starts_with("readme")
                || ["docs", "doc", "文档"]
                    .iter()
                    .any(|s| lower.split('/').any(|p| p == *s))
            {
                Some(1)
            } else {
                None
            }
        }
        "rs" | "cs" | "ts" | "tsx" | "js" | "mjs" | "jsx" | "vue" | "svelte" | "py" | "go"
        | "java" | "kt" | "swift" | "dart" | "c" | "cpp" | "cc" | "hpp" | "h" | "lua" | "gd"
        | "rb" | "php" | "scala" | "fs"
            if !lower.starts_with("docs/") =>
        {
            Some(2)
        }
        _ => None,
    }
}

fn read(root: &Path, name: &str, limit: usize) -> Option<String> {
    // Git may list a tracked path whose parent has been replaced by a junction.
    let path = crate::files::target(root, name).ok()?;
    if !path.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(limit as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.contains(&0) {
        return None;
    }
    Some(
        String::from_utf8_lossy(&buf)
            .trim_start_matches('\u{feff}')
            .to_string(),
    )
}

#[derive(Default)]
struct Section {
    title: String,
    subsection: bool,
    location: String,
    summary: String,
    body: String,
    paths: Vec<String>,
    table: bool,
}
fn sections(path: &str, text: &str) -> Vec<Section> {
    let mut out = vec![];
    let mut section = Section {
        location: format!("{path}:1"),
        ..Default::default()
    };
    let mut code = false;
    for (no, line) in text.lines().enumerate() {
        let s = line.trim();
        if s.starts_with("```") {
            code = !code;
            continue;
        }
        if code || s.is_empty() {
            continue;
        }
        if s.starts_with('#') {
            if !section.body.is_empty() || !section.title.is_empty() {
                out.push(section)
            }
            let title = s
                .trim_start_matches('#')
                .trim()
                .trim_start_matches(|c: char| c.is_ascii_digit() || ".、 ".contains(c));
            section = Section {
                subsection: s.starts_with("##"),
                title: title
                    .trim_matches(['*', '\x60', ' '])
                    .chars()
                    .take(48)
                    .collect(),
                location: format!("{path}:{}", no + 1),
                ..Default::default()
            };
            continue;
        }
        if s.starts_with('|') {
            let cells = s
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect::<Vec<_>>();
            if let Some(label) = cells.iter().find(|x| !x.is_empty()) {
                let title = label.trim_matches('`');
                let summary = cells
                    .iter()
                    .filter(|c| {
                        !c.starts_with('[')
                            && !c.contains('/')
                            && **c != *label
                            && priority(c.trim_matches('`')) != Some(2)
                    })
                    .max_by_key(|s| s.len())
                    .copied()
                    .unwrap_or("");
                if !title.starts_with(['-', ':']) && !summary.is_empty() {
                    let mut row = Section {
                        title: title.into(),
                        location: format!("{path}:{}", no + 1),
                        summary: short(summary),
                        body: s.into(),
                        table: true,
                        ..Default::default()
                    };
                    row.paths = paths(s);
                    out.push(row);
                }
            }
            continue;
        }
        if section.summary.is_empty() && !s.starts_with(['!', '<', '-']) {
            section.summary = short(s)
        }
        section.paths.extend(paths(s));
        section.body.push_str(s);
        section.body.push('\n');
    }
    out.push(section);
    out
}

fn paths(s: &str) -> Vec<String> {
    let mut names = vec![];
    for token in s.split(['\x60', '(', ')', '|', ' ', '\t', '：', '，', '。']) {
        let name = token.trim_start_matches("./").trim_end_matches('/');
        if !name.is_empty() && (name.contains('/') || priority(name) == Some(2)) {
            names.push(name.to_owned());
        }
    }
    names
}

fn usable(title: &str) -> bool {
    !title.is_empty()
        && !title.contains(['/', '\\', '[', ']', '，', '、', '。', '？', '：'])
        && !title.ends_with(['_', '-'])
        && priority(title) != Some(2)
        && title.chars().count() <= 30
        && !matches!(
            normalize(title).as_str(),
            "overview"
                | "design"
                | "architecture"
                | "readme"
                | "modules"
                | "目录"
                | "概述"
                | "架构"
                | "模块"
                | "系统设计"
                | "模块设计"
                | "项目设计"
                | "项目结构"
                | "工程结构"
                | "使用说明"
                | "目录结构"
                | "项目架构"
                | "架构设计"
                | "简介"
                | "目标"
                | "设计"
                | "安装"
                | "开发"
                | "接入指南"
                | "快速开始"
                | "使用方法"
                | "部署"
                | "用法"
        )
}
fn stem(path: &str) -> &str {
    path.rsplit('/').next().unwrap().split('.').next().unwrap()
}
fn area(path: &str) -> String {
    let mut parts: Vec<_> = path.split('/').collect();
    let filename = parts.pop().unwrap();
    // Prefer domain directories beneath a Unity package or scripts directory.
    if let Some(i) = parts
        .iter()
        .rposition(|p| matches!(*p, "Scripts" | "Assets" | "packages" | "Packages"))
    {
        parts.drain(..=i);
        if parts.first().is_some_and(|p| p.starts_with("com.")) {
            parts.remove(0);
        }
    }
    while parts.first().is_some_and(|p| {
        matches!(
            *p,
            "src"
                | "lib"
                | "source"
                | "Source"
                | "Runtime"
                | "Framework"
                | "modules"
                | "features"
                | "internal"
                | "pkg"
                | "main"
                | "java"
                | "kotlin"
        )
    }) {
        parts.remove(0);
    }
    if let Some(key) = parts.first() {
        return key.to_string();
    }
    let key = stem(filename);
    if matches!(
        key,
        "mod" | "index" | "__init__" | "main" | "lib" | "Program" | "App"
    ) {
        return "入口".into();
    }
    let stripped = key.trim_end_matches("Module").trim_end_matches("Service");
    if stripped.is_empty() { key } else { stripped }.to_string()
}

fn declarations(text: &str) -> Vec<String> {
    let mut symbols = vec![];
    for line in text.lines() {
        let s = line.trim();
        if s.starts_with(['/', '#', '*']) {
            continue;
        }
        let mut tokens = words(s);
        if let Some(t) = tokens.find(|t| {
            matches!(
                *t,
                "class" | "struct" | "interface" | "enum" | "trait" | "record" | "object" | "type"
            )
        }) {
            if let Some(name) = tokens
                .next()
                .filter(|s| s.starts_with(char::is_uppercase) && s.len() > 2)
            {
                if t != "type" || s.starts_with("type ") || s.contains("export type") {
                    symbols.push(name.to_string());
                }
            }
        }
    }
    symbols
}
struct File {
    path: String,
    text: String,
    symbols: Vec<String>,
}

fn documentation<'a>(docs: &'a [Section], key: &str, files: &[File]) -> Option<&'a Section> {
    let mut best = 0;
    let mut chosen = None;
    let norm = normalize(key);
    let mut paths = BTreeSet::new();
    for file in files {
        paths.insert(file.path.as_str());
        for (end, _) in file.path.match_indices('/') {
            paths.insert(&file.path[..end]);
        }
    }
    for d in docs {
        let mut score = 0;
        if key.strip_prefix("doc:") == Some(&d.title)
            && d.paths.iter().any(|p| paths.contains(p.as_str()))
        {
            return Some(d);
        }
        if normalize(&d.title) == norm {
            score = 100
        } else if words(&d.title).any(|w| normalize(w) == norm) {
            score = 65
        }
        if d.paths.iter().any(|p| paths.contains(p.as_str())) {
            score = score.max(if d.table {
                92
            } else if usable(&d.title) {
                90
            } else {
                55
            });
        } else if !d.table && !d.subsection && normalize(stem(&d.location)) == norm {
            score = score.max(70);
        }
        if score < 50
            && files
                .iter()
                .flat_map(|f| f.symbols.iter())
                .take(24)
                .any(|s| d.title.contains(s))
        {
            score = 60
        }
        if score < 20
            && files
                .iter()
                .flat_map(|f| f.symbols.iter())
                .take(16)
                .any(|s| d.body.contains(s))
        {
            score = if d.table { 45 } else { 20 }
        }
        if score > best {
            best = score;
            chosen = Some(d);
        }
    }
    chosen
}

fn infer(key: &str, files: &[File], docs: &[Section]) -> Module {
    let section = documentation(docs, key, files);
    let mut title = key
        .strip_prefix("doc:")
        .map(String::from)
        .unwrap_or_else(|| key.replace(['_', '-'], " "));
    let mut summary = String::new();
    if let Some(d) = section {
        let direct = d.paths.iter().any(|p| {
            files
                .iter()
                .any(|f| f.path == *p || f.path.starts_with(&format!("{p}/")))
        });
        let named_doc = !d.table && !d.subsection && normalize(stem(&d.location)) == normalize(key);
        let design = d.table || priority(d.location.rsplit_once(':').unwrap().0) == Some(0);
        if usable(&d.title)
            && d.title.chars().count() <= 22
            && (named_doc
                || (direct && design && !d.title.contains(['，', '、', '。']))
                || words(&d.title).any(|w| normalize(w) == normalize(key)))
        {
            title = d.title.clone();
        }
        if direct || named_doc || (d.table && !d.title.ends_with('_')) || title == d.title {
            summary = d.summary.clone();
        }
    }
    if summary.is_empty() {
        summary = files
            .iter()
            .find_map(|f| {
                f.text
                    .lines()
                    .take(12)
                    .find_map(|s| s.trim().strip_prefix("//!").map(short))
            })
            .unwrap_or_default()
    }
    let symbols = files
        .iter()
        .flat_map(|f| f.symbols.iter().cloned())
        .take(8)
        .collect::<Vec<_>>();
    if summary.is_empty() {
        summary = if symbols.is_empty() {
            format!("源码入口 {}", files[0].path)
        } else {
            format!(
                "主要类型 {}",
                symbols
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("、")
            )
        }
    }
    Module {
        key: key.into(),
        title,
        summary,
        document: section.map(|s| s.location.clone()),
        files: files.iter().take(5).map(|f| f.path.clone()).collect(),
        file_count: files.len(),
        symbols,
        dependencies: BTreeMap::new(),
    }
}

fn connect(modules: &mut [Module], groups: &BTreeMap<String, Vec<File>>) {
    // A name with more than one possible owner is not evidence of a dependency.
    let mut aliases: HashMap<String, BTreeSet<usize>> = HashMap::new();
    let mut types: HashMap<String, BTreeSet<usize>> = HashMap::new();
    for (i, m) in modules.iter().enumerate() {
        for file in &groups[&m.key] {
            for name in [area(&file.path).as_str(), stem(&file.path)] {
                if name.len() > 1
                    && !matches!(name, "lib" | "mod" | "index" | "main" | "__init__" | "入口")
                {
                    aliases
                        .entry(name.to_ascii_lowercase())
                        .or_default()
                        .insert(i);
                }
            }
            for sym in &file.symbols {
                types.entry(sym.clone()).or_default().insert(i);
            }
        }
    }
    let titles: Vec<_> = modules.iter().map(|m| m.title.clone()).collect();
    for (i, m) in modules.iter_mut().enumerate() {
        for file in &groups[&m.key] {
            let rust = file.path.ends_with(".rs");
            let mut in_use = false;
            for (line_no, line) in file.text.lines().enumerate() {
                let s = line.split("//").next().unwrap_or("").trim();
                if s.starts_with('/') || s.starts_with('*') || s.starts_with("///") {
                    continue;
                }
                if rust && (s.starts_with("use ") || s.starts_with("pub use ")) {
                    in_use = true
                }
                let use_line = in_use;
                let import = in_use
                    || s.starts_with("import ")
                    || s.starts_with("from ")
                    || s.starts_with("using ")
                    || s.contains("require(")
                    || s.contains("::")
                    || s.starts_with("mod ")
                    || s.starts_with("#include")
                    || s.contains(" from \"")
                    || s.contains(" from '");
                if s.contains(';') {
                    in_use = false
                }
                if s.starts_with('#') && !import {
                    continue;
                }
                let code = if import && !rust {
                    s
                } else {
                    s.split(['"', '\'']).next().unwrap_or("")
                };
                for w in words(code) {
                    let owners = if rust {
                        if !import || !w.starts_with(char::is_lowercase) {
                            continue;
                        }
                        // A local variable on a line containing :: is not a module.
                        let Some(owner) = aliases.get(w) else {
                            continue;
                        };
                        if !use_line && !s.starts_with("mod ") && !code.contains(&format!("{w}::"))
                        {
                            continue;
                        }
                        Some(owner)
                    } else {
                        types.get(w).or_else(|| {
                            if import {
                                aliases.get(&w.to_ascii_lowercase())
                            } else {
                                None
                            }
                        })
                    };
                    if let Some(set) = owners.filter(|v| v.len() == 1) {
                        let dst = *set.first().unwrap();
                        if i != dst {
                            m.dependencies
                                .entry(titles[dst].clone())
                                .or_insert_with(|| format!("{}:{} · {w}", file.path, line_no + 1));
                        }
                    }
                }
            }
        }
    }
}

// Explicit architecture sections can split one directory into several modules,
// or gather multiple entry files into a single feature. Unmentioned files keep
// their directory grouping. A path mentioned by competing sections is ambiguous.
fn group_files(docs: &[Section], files: Vec<File>) -> BTreeMap<String, Vec<File>> {
    let mut bindings: HashMap<&str, Option<&str>> = HashMap::new();
    for d in docs.iter().filter(|d| {
        (d.subsection || d.table)
            && usable(&d.title)
            && priority(d.location.rsplit_once(':').unwrap().0) == Some(0)
    }) {
        for path in &d.paths {
            bindings
                .entry(path)
                .and_modify(|title| {
                    if *title != Some(&d.title) {
                        *title = None;
                    }
                })
                .or_insert(Some(&d.title));
        }
    }
    let mut groups: BTreeMap<String, Vec<File>> = BTreeMap::new();
    for file in files {
        let mut path = file.path.as_str();
        let mut key = area(path);
        loop {
            if let Some(title) = bindings.get(path) {
                if let Some(title) = title {
                    key = format!("doc:{title}");
                }
                break;
            }
            let Some((parent, _)) = path.rsplit_once('/') else {
                break;
            };
            path = parent;
        }
        if !key.is_empty() {
            groups.entry(key).or_default().push(file);
        }
    }
    groups
}

pub fn scan(root: &Path) -> Result<Graph> {
    let head = git(root, &["rev-parse", "HEAD"])?;
    let listing = command("git")
        .current_dir(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()?;
    ensure!(listing.status.success(), "无法枚举工程文件");
    let mut names = listing
        .stdout
        .split(|b| *b == 0)
        .filter_map(|s| {
            let name = std::str::from_utf8(s).ok()?;
            Some((priority(name)?, name))
        })
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    let mut graph = Graph {
        head,
        ..Default::default()
    };
    let mut docs = vec![];
    let mut files = vec![];
    let mut budget = MAX_BYTES;
    for (kind, name) in names {
        let is_doc = kind < 2;
        if (is_doc && graph.documents >= 48) || graph.sources >= MAX_FILES || budget == 0 {
            graph.skipped += 1;
            continue;
        }
        let Some(text) = read(
            root,
            name,
            budget.min(if is_doc { 256 * 1024 } else { 96 * 1024 }),
        ) else {
            graph.skipped += 1;
            continue;
        };
        budget = budget.saturating_sub(text.len());
        if is_doc {
            docs.extend(sections(name, &text));
            graph.documents += 1;
        } else {
            let symbols = declarations(&text);
            files.push(File {
                path: name.into(),
                symbols,
                text,
            });
            graph.sources += 1;
        }
    }
    let groups = group_files(&docs, files);
    let mut ranked: Vec<_> = groups.iter().collect();
    ranked.sort_by_key(|(_, files)| std::cmp::Reverse(files.len()));
    let mut titles = BTreeSet::new();
    for (key, files) in ranked {
        if graph.modules.len() >= MAX_MODULES {
            graph.skipped += files.len();
            continue;
        }
        let mut m = infer(key, files, &docs);
        if !titles.insert(m.title.to_lowercase()) {
            m.title = key.clone();
            if !titles.insert(m.title.to_lowercase()) {
                graph.skipped += files.len();
                continue;
            }
        }
        graph.modules.push(m);
    }
    connect(&mut graph.modules, &groups);
    if graph.modules.is_empty() {
        for d in docs
            .iter()
            .filter(|d| !d.table && usable(&d.title) && !d.summary.is_empty())
            .take(MAX_MODULES)
        {
            if titles.insert(d.title.to_lowercase()) {
                graph.modules.push(Module {
                    key: format!("doc:{}", d.title),
                    title: d.title.clone(),
                    summary: d.summary.clone(),
                    document: Some(d.location.clone()),
                    ..Default::default()
                });
            }
        }
    }
    Ok(graph)
}
