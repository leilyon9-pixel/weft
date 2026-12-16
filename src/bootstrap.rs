//! Recover the initial module graph from the checkout. The scanner never invokes project code.
use crate::project::{Project, git};
use anyhow::{Result, ensure};
use rusqlite::{Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

mod scan;
pub use scan::scan;
#[cfg(test)]
mod tests;

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Module {
    pub key: String,
    pub title: String,
    pub summary: String,
    pub document: Option<String>,
    pub files: Vec<String>,
    pub file_count: usize,
    pub symbols: Vec<String>,
    // Target title -> representative reference, not a launch dependency.
    pub dependencies: BTreeMap<String, String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Graph {
    pub head: String,
    pub documents: usize,
    pub sources: usize,
    pub skipped: usize,
    pub modules: Vec<Module>,
}

#[derive(Debug, Default, Serialize)]
pub struct Added {
    pub modules: usize,
    pub links: usize,
    pub matched: usize,
    pub skipped: usize,
}

pub fn reports(p: &Project) -> Result<HashMap<i64, Module>> {
    let mut stmt = p.db.prepare("SELECT node, report FROM module_sources")?;
    let mut out = HashMap::new();
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))? {
        let (id, body) = row?;
        out.insert(id, serde_json::from_str(&body)?);
    }
    Ok(out)
}

pub fn initialize(p: &Project) -> Result<Added> {
    if !p.nodes()?.is_empty() {
        return Ok(Added::default());
    }
    apply(p, &scan(&p.root)?, false)
}

/// Recheck emptiness inside the write transaction. A slow initial scan must never
/// overwrite a manual edit or a graph created in another process.
pub fn apply(p: &Project, graph: &Graph, extend: bool) -> Result<Added> {
    ensure!(
        git(&p.root, &["rev-parse", "HEAD"])? == graph.head,
        "扫描期间切换了版本，请重新扫描"
    );
    let tx = Transaction::new_unchecked(&p.db, TransactionBehavior::Immediate)?;
    let nodes = p.nodes()?;
    let mut added = Added::default();
    if !extend && !nodes.is_empty() {
        return Ok(added);
    }
    let prev = reports(p)?;
    let mut ids = HashMap::new();
    for module in &graph.modules {
        let mut existing = nodes.iter().filter(|n| {
            n.kind == "Module"
                && (n.title.eq_ignore_ascii_case(&module.title)
                    || prev.get(&n.id).is_some_and(|m| m.key == module.key))
        });
        let id = if let Some(n) = existing.next() {
            if existing.next().is_some() || ids.values().any(|&id| id == n.id) {
                added.skipped += 1;
                continue;
            }
            added.matched += 1;
            n.id
        } else {
            let id = Project::insert(&tx, None, "Module", &module.title, &graph.head, "", "")?;
            added.modules += 1;
            id
        };
        tx.execute(
            "INSERT INTO module_sources(node,origin,report) VALUES(?,?,?)
            ON CONFLICT(node) DO UPDATE SET origin=excluded.origin,report=excluded.report",
            params![id, module.key, serde_json::to_string(module)?],
        )?;
        ids.insert(&module.title, id);
    }
    for m in &graph.modules {
        let Some(&src) = ids.get(&m.title) else {
            continue;
        };
        for dep in m.dependencies.keys() {
            let Some(&dst) = ids.get(dep) else { continue };
            // If the previous scan already proposed this edge, respect a manual removal.
            if src != dst
                && !prev
                    .get(&src)
                    .is_some_and(|old| old.dependencies.contains_key(dep))
            {
                added.links += tx.execute(
                    "INSERT OR IGNORE INTO links(src,dst) VALUES(?,?)",
                    params![src, dst],
                )?;
            }
        }
    }
    tx.commit()?;
    Ok(added)
}

impl Graph {
    pub fn description(&self, a: &Added) -> String {
        if self.modules.is_empty() {
            return "未找到可识别的设计文档或源码，可手动新建模块或稍后重新扫描。".into();
        }
        let mut msg = format!(
            "读取 {} 份文档、{} 个源码文件 · 新增 {} 个模块、{} 条依赖 · 匹配 {} 个模块",
            self.documents, self.sources, a.modules, a.links, a.matched
        );
        if self.skipped + a.skipped > 0 {
            msg.push_str(&format!(" · 跳过 {} 项", self.skipped + a.skipped));
        }
        msg
    }
}
