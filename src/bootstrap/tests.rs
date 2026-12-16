use super::*;
use crate::project::{git, snapshot};
use std::fs;
use tempfile::tempdir;

#[test]
fn existing_project_gets_documented_graph() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    git(root, &["init"])?;
    fs::create_dir(root.join("docs"))?;
    fs::create_dir(root.join("src"))?;
    fs::write(
        root.join("docs/architecture.md"),
        "# 项目设计\n## 商店\n负责购买与结算。入口 `src/shop.rs`。\n## 背包\n保存物品并校验容量。`src/bag.rs`\n",
    )?;
    fs::write(
        root.join("src/shop.rs"),
        "use crate::bag::Inventory;\npub struct Shop;",
    )?;
    fs::write(root.join("src/bag.rs"), "pub struct Inventory;")?;
    snapshot(root)?;
    let p = Project::open(root)?;
    initialize(&p)?;
    let nodes = p.nodes()?;
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|n| n.kind == "Module"));
    let shop = nodes.iter().find(|n| n.title == "商店").unwrap();
    let bag = nodes.iter().find(|n| n.title == "背包").unwrap();
    let link: (i64, i64) = p.db.query_row("SELECT src,dst FROM links", [], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    assert_eq!(link, (shop.id, bag.id));
    let sources = reports(&p)?;
    assert_eq!(
        sources[&shop.id].document.as_deref(),
        Some("docs/architecture.md:2")
    );
    assert!(sources[&shop.id].summary.contains("购买与结算"));
    assert!(sources[&shop.id].dependencies["背包"].starts_with("src/shop.rs:1"));
    p.position(shop.id, 888., 222.)?;
    initialize(&p)?;
    p.db.execute("DELETE FROM links", [])?;
    let added = apply(&p, &scan(root)?, true)?;
    assert_eq!((added.modules, added.links, added.matched), (0, 0, 2));
    assert_eq!(p.nodes()?.len(), 2);
    assert_eq!(p.nodes()?.iter().find(|n| n.id == shop.id).unwrap().x, 888.);
    assert_eq!(git(root, &["status", "--porcelain"])?, "");
    Ok(())
}

#[test]
fn architecture_can_group_files_inside_one_directory() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    git(root, &["init"])?;
    fs::create_dir_all(root.join("src/game"))?;
    fs::write(
        root.join("设计.md"),
        "## 商店\n结算 `src/game/shop.ts` 和 `src/game/price.ts`。\n## 背包\n保存 `src/game/bag.ts`。",
    )?;
    fs::write(
        root.join("src/game/shop.ts"),
        "import { Bag } from './bag';",
    )?;
    fs::write(root.join("src/game/price.ts"), "export const price = 10;")?;
    fs::write(root.join("src/game/bag.ts"), "export class Bag {}")?;
    snapshot(root)?;
    let graph = scan(root)?;
    assert_eq!(graph.modules.len(), 2);
    let shop = &graph.modules[0];
    assert_eq!(shop.title, "商店");
    assert_eq!(shop.file_count, 2);
    assert_eq!(shop.dependencies.len(), 1);
    assert!(shop.dependencies.contains_key("背包"));
    Ok(())
}

#[test]
fn background_scan_respects_manual_work_and_branch_changes() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    git(root, &["init"])?;
    fs::write(root.join("Shop.cs"), "class Shop { Wallet wallet; }")?;
    fs::write(root.join("Wallet.cs"), "class Wallet {}")?;
    snapshot(root)?;
    let p = Project::open(root)?;
    let graph = scan(root)?;
    let id = p.add(None, "Shop")?;
    p.db.execute("UPDATE nodes SET decision='保留手工约定' WHERE id=?", [id])?;
    p.position(id, 308., 56.)?;
    assert_eq!(apply(&p, &graph, false)?.modules, 0);
    assert!(reports(&p)?.is_empty());
    let added = apply(&p, &graph, true)?;
    assert_eq!((added.modules, added.links, added.matched), (1, 1, 1));
    let nodes = p.nodes()?;
    let shop = nodes.iter().find(|n| n.id == id).unwrap();
    assert_eq!(shop.decision, "保留手工约定");
    assert_eq!(shop.x, 308.);
    assert_ne!(nodes.iter().find(|n| n.id != id).unwrap().x, shop.x);
    snapshot(root)?;
    assert!(apply(&p, &graph, true).is_err());
    Ok(())
}

#[test]
fn filters_files_and_avoids_spurious_references() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    git(root, &["init"])?;
    fs::write(root.join(".gitignore"), "ignored.rs\n")?;
    fs::write(root.join("ignored.rs"), "")?;
    fs::create_dir(root.join("vendor"))?;
    fs::write(root.join("vendor/dep.rs"), "")?;
    fs::write(root.join("ui.rs"), "struct Screen;")?;
    fs::write(
        root.join("main.rs"),
        "let (tx, ui) = mpsc::channel();\n// ui::draw();",
    )?;
    snapshot(root)?;
    let g = scan(root)?;
    assert_eq!((g.sources, g.modules.len()), (2, 2));
    assert!(g.modules.iter().all(|m| m.dependencies.is_empty()));
    Ok(())
}

#[test]
fn design_only_project_keeps_section_sources() -> Result<()> {
    let dir = tempdir()?;
    let root = dir.path();
    git(root, &["init"])?;
    snapshot(root)?;
    assert!(scan(root)?.modules.is_empty());
    fs::write(
        root.join("设计.md"),
        "# 项目设计\n## 地图\n根据种子生成地形。\n## 商店\n负责结算。\n",
    )?;
    let graph = scan(root)?;
    assert_eq!(graph.modules.len(), 2);
    assert_eq!(graph.modules[0].document.as_deref(), Some("设计.md:2"));
    assert!(
        graph
            .modules
            .iter()
            .all(|m| m.dependencies.is_empty() && m.file_count == 0)
    );
    Ok(())
}
