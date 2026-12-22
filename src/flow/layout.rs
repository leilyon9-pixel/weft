//! Where the user put a workflow's nodes on the canvas. Kept in layout.json
//! beside the definition and no part of it: moving a node changes no
//! fingerprint, and run snapshots do not copy it.

use super::definition::definition_lock;
use crate::files;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io::Write, path::Path};

/// The top left corner of each placed card, in canvas coordinates, by node ID.
pub type Layout = BTreeMap<String, [i32; 2]>;

/// How far from the origin a node may be placed: far beyond any use, and small
/// enough that the canvas arithmetic stays exact.
pub const LIMIT: i32 = 1_000_000;

fn within(position: &[i32; 2]) -> bool {
    position.iter().all(|c| c.unsigned_abs() <= LIMIT as u32)
}

const FILE: &str = "layout.json";
const VERSION: u32 = 1;
/// How far a copied node lands from its original.
const COPY_OFFSET: i32 = 24;

#[derive(Serialize, Deserialize)]
struct Document {
    version: u32,
    nodes: BTreeMap<String, Point>,
}

#[derive(Serialize, Deserialize)]
struct Point {
    x: i64,
    y: i64,
}

fn read(dir: &Path) -> Result<Layout> {
    if !dir.join(FILE).try_exists()? {
        return Ok(Layout::new());
    }
    let file = files::target(dir, FILE)?;
    let text = fs::read_to_string(&file).with_context(|| format!("无法读取 {}", file.display()))?;
    let document: Document =
        serde_json::from_str(&text).with_context(|| format!("{} 格式有误", file.display()))?;
    ensure!(
        document.version == VERSION,
        "不支持布局版本 {}",
        document.version
    );
    Ok(document
        .nodes
        .into_iter()
        // A node placed out of bounds counts as not placed.
        .filter_map(|(id, p)| {
            let position = [i32::try_from(p.x).ok()?, i32::try_from(p.y).ok()?];
            within(&position).then_some((id, position))
        })
        .collect())
}

/// No file means nothing has been placed. A damaged one is an error.
pub fn load(dir: &Path) -> Result<Layout> {
    let _guard = definition_lock(false)?;
    read(dir)
}

/// Reads, edits and atomically replaces the file under the lock shared with
/// other processes, so each keeps what the others placed.
fn change(dir: &Path, edit: impl FnOnce(&mut Layout)) -> Result<()> {
    let _guard = definition_lock(true)?;
    let before = read(dir)?;
    let mut after = before.clone();
    edit(&mut after);
    if after == before {
        return Ok(());
    }
    ensure!(
        after.values().all(within),
        "节点坐标需要在 ±{LIMIT} 以内"
    );
    let document = Document {
        version: VERSION,
        nodes: after
            .into_iter()
            .map(|(id, [x, y])| {
                let point = Point {
                    x: x.into(),
                    y: y.into(),
                };
                (id, point)
            })
            .collect(),
    };
    let mut temporary = tempfile::NamedTempFile::new_in(dir)?;
    writeln!(temporary, "{}", serde_json::to_string_pretty(&document)?)?;
    temporary.persist(files::target(dir, FILE)?)?;
    Ok(())
}

/// Places the nodes given a position and forgets those given none. Entries not
/// named stay as they are.
pub fn update(dir: &Path, changes: &BTreeMap<String, Option<[i32; 2]>>) -> Result<()> {
    record(dir, changes, &Layout::new())
}

/// `update`, also writing down where `others` stand unless they are placed
/// already, so that none of them shifts to make way.
pub fn record(
    dir: &Path,
    changes: &BTreeMap<String, Option<[i32; 2]>>,
    others: &Layout,
) -> Result<()> {
    change(dir, |layout| {
        for (other, position) in others {
            layout.entry(other.clone()).or_insert(*position);
        }
        for (id, position) in changes {
            match position {
                Some(position) => layout.insert(id.clone(), *position),
                None => layout.remove(id),
            };
        }
    })
}

/// The position follows its node to a new name.
pub fn rename(dir: &Path, old: &str, new: &str) -> Result<()> {
    if old == new {
        return Ok(());
    }
    change(dir, |layout| {
        match layout.remove(old) {
            Some(position) => layout.insert(new.into(), position),
            None => layout.remove(new),
        };
    })
}

/// A copy of a placed node goes just beside it.
pub fn copy(dir: &Path, from: &str, to: &str) -> Result<()> {
    change(dir, |layout| {
        match layout.get(from).copied() {
            Some(at) => layout.insert(to.into(), at.map(|c| (c + COPY_OFFSET).min(LIMIT))),
            None => layout.remove(to),
        };
    })
}

/// Back to the automatic arrangement.
pub fn clear(dir: &Path) -> Result<()> {
    let _guard = definition_lock(true)?;
    if dir.join(FILE).try_exists()? {
        fs::remove_file(files::target(dir, FILE)?)?;
    }
    Ok(())
}
