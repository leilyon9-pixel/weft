use crate::{
    project::{self, Project, git},
    runner::{self, Route},
};
use anyhow::Result;
use std::{
    fs,
    path::Path,
    sync::{Arc, atomic::AtomicBool, mpsc},
};
use tempfile::tempdir;

fn repo(dir: &Path) -> Result<()> {
    git(dir, &["init"])?;
    fs::write(dir.join("combat.txt"), "heavy = 4\n")?;
    project::snapshot(dir)?;
    Ok(())
}
#[test]
fn branches_restore_content_and_only_inherit_selected_history() -> Result<()> {
    let dir = tempdir()?;
    let w = tempdir()?;
    repo(dir.path())?;
    let project = Project::open(dir.path())?;
    assert!(Project::open(dir.path()).is_err());
    project.add(None, "test module")?;
    let module = project.nodes()?.remove(0);
    let task_id = project.add(Some(&module), "Heavy attack")?;
    let task = project
        .nodes()?
        .into_iter()
        .find(|n| n.id == task_id)
        .unwrap();
    let (first, base, _) = project.start(&task, "baseline", "test")?;
    let a = w.path().join("base");
    project::create_worktree(dir.path(), &a, &base)?;
    fs::write(a.join("combat.txt"), "heavy = 5\n")?;
    project.finish(first, Ok(("five".into(), project::snapshot(&a)?)))?;
    let original = project
        .nodes()?
        .into_iter()
        .find(|n| n.id == first)
        .unwrap();
    let mut ids = vec![];
    for name in ["A", "B"] {
        let (id, base, context) = project.start(&original, name, "test")?;
        assert!(context.contains("five"));
        assert!(!context.contains("discarded!"));
        let dest = w.path().join(name);
        project::create_worktree(dir.path(), &dest, &base)?;
        assert_eq!(
            fs::read_to_string(dest.join("combat.txt"))?.trim_end(),
            "heavy = 5"
        );
        fs::write(dest.join("combat.txt"), name)?;
        project.finish(id, Ok(("discarded!".into(), project::snapshot(&dest)?)))?;
        ids.push(id);
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("combat.txt"))?,
        "heavy = 4\n"
    );
    assert!(project.add(Some(&task), "child").is_err());
    project.db.execute(
        "UPDATE nodes SET decision='confirmed!' WHERE id=?",
        [ids[0]],
    )?;
    let another = project.add(Some(&module), "later")?;
    let context = Project::context(&project.nodes()?, another)?;
    assert!(context.contains("confirmed!"));
    assert!(!context.contains("discarded!"));
    let (_, _, _) = project.start(&original, "interrupted", "test")?;
    drop(project);
    let reopened = Project::open(dir.path())?;
    let nodes = reopened.nodes()?;
    assert_eq!(nodes.last().unwrap().status, "中断");
    assert_ne!(
        nodes.iter().find(|n| n.id == ids[0]).unwrap().snapshot,
        nodes.iter().find(|n| n.id == ids[1]).unwrap().snapshot
    );
    Ok(())
}

#[test]
#[ignore = "runs one live Codex subscription turn"]
fn codex_live() -> Result<()> {
    let dir = tempdir()?;
    repo(dir.path())?;
    let (tx, _rx) = mpsc::channel();
    let reply = runner::execute(
        Route::Codex,
        dir.path(),
        "Using pinode_files, read combat.txt and update heavy from 4 to 7. Reply briefly.",
        "",
        Arc::new(AtomicBool::new(false)),
        &tx,
        &mpsc::channel().0,
    )?;
    assert_eq!(
        fs::read_to_string(dir.path().join("combat.txt"))?.trim(),
        "heavy = 7",
        "{reply}"
    );
    Ok(())
}

#[test]
#[ignore = "runs one live GPT turn through the ACP editor client"]
fn gpt_acp_live() -> Result<()> {
    let repo_dir = tempdir()?;
    let sandbox = tempdir()?;
    repo(repo_dir.path())?;
    let project = Project::open(repo_dir.path())?;
    project.add(None, "test module")?;
    let module = project.nodes()?.remove(0);
    let task_id = project.add(Some(&module), "命中停顿换算")?;
    let task = project
        .nodes()?
        .into_iter()
        .find(|n| n.id == task_id)
        .unwrap();
    let (id,base,prompt)=project.start(&task,"At 60 fps, how many milliseconds are 6 frames? Answer with just the number, without tools.",Route::CodexAcp.name())?;
    let dir = sandbox.path().join("turn");
    project::create_worktree(repo_dir.path(), &dir, &base)?;
    let (tx, _) = mpsc::channel();
    let (ui, events) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let deadline = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(90));
        deadline.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let reply = runner::execute(Route::CodexAcp, &dir, &prompt, "", stop, &tx, &ui)?;
    let stream: String = events
        .try_iter()
        .filter_map(|e| match e {
            runner::acp::Event::Text(s) => Some(s),
            _ => None,
        })
        .collect();
    assert!(reply.contains("100"), "{reply}");
    assert_eq!(reply, stream);
    project.finish(id, Ok((reply, project::snapshot(&dir)?)))?;
    drop(project);
    let persisted = Project::open(repo_dir.path())?.nodes()?.pop().unwrap();
    assert_eq!(persisted.id, id);
    assert_eq!(persisted.status, "已完成");
    assert!(persisted.reply.contains("100"));
    Ok(())
}

#[test]
fn worktree_file_tools_edit_only_expected_text() -> Result<()> {
    use serde_json::json;
    let root = tempdir()?;
    repo(root.path())?;
    let run = |args| crate::files::run(root.path(), &args);
    assert!(run(json!({"action":"read","path":"../combat.txt"})).is_err());
    assert!(run(json!({"action":"read","path":".git/config"})).is_err());
    run(json!({"action":"replace","path":"combat.txt","old":"4","text":"7"}))?;
    assert!(run(json!({"action":"read","path":"combat.txt"}))?.contains("7"));
    assert!(run(json!({"action":"replace","path":"combat.txt","old":"4","text":"8"})).is_err());
    run(json!({"action":"create","path":"combat2.txt","text":"next"}))?;
    assert!(run(json!({"action":"create","path":"combat2.txt","text":"changed"})).is_err());
    Ok(())
}
#[test]
fn run_rust_validation_on_project_snapshot() -> Result<()> {
    let dir = tempdir()?;
    fs::create_dir(dir.path().join("src"))?;
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname=\"pinode-test\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )?;
    fs::write(
        dir.path().join("src/lib.rs"),
        "#[test] fn game_test() { assert_eq!(1+1,2); }\n",
    )?;
    let (tx, _) = mpsc::channel();
    let result = runner::execute(
        Route::RustTests,
        dir.path(),
        "",
        "",
        Arc::new(AtomicBool::new(false)),
        &tx,
        &mpsc::channel().0,
    )?;
    assert!(result.contains("1 passed"));
    Ok(())
}
