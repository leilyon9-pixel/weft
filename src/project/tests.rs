use super::{ContextSourceKind, DecisionScope, Node, Project, git, snapshot};
use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::Path;
use tempfile::tempdir;

fn repo(dir: &Path) -> Result<String> {
    git(dir, &["init"])?;
    snapshot(dir)
}

fn node(project: &Project, id: i64) -> Result<Node> {
    project
        .nodes()?
        .into_iter()
        .find(|node| node.id == id)
        .context("missing node")
}

#[test]
fn gui_and_cli_share_graph_and_recover_only_inactive_owners() -> Result<()> {
    let dir = tempdir()?;
    let head = repo(dir.path())?;
    let gui = Project::open(dir.path())?;
    assert!(gui.nodes()?.is_empty());
    gui.add(None, "test module")?;
    let module = gui.nodes()?.remove(0);
    let task = node(&gui, gui.add(Some(&module), "shared task")?)?;
    let (gui_turn, _, _) = gui.start(&task, "gui", "test")?;

    assert!(Project::open(dir.path()).is_err());
    let version = gui.data_version()?;
    let cli = Project::open_cli(dir.path())?;
    let (cli_turn, _, _) = cli.start(&task, "cli", "test")?;
    assert_ne!(gui.data_version()?, version);
    assert_eq!(node(&cli, gui_turn)?.status, "运行中");
    assert_eq!(node(&gui, cli_turn)?.status, "运行中");
    assert!(
        gui.finish(cli_turn, Ok(("stolen result".into(), head.clone())))
            .is_err()
    );
    assert!(!gui.recover_interrupted()?);
    assert!(node(&gui, cli_turn)?.y > node(&gui, gui_turn)?.y);

    cli.db
        .execute("INSERT INTO events VALUES(?,'CLI event')", [cli_turn])?;
    let running_worker = cli.keep_session_alive();
    drop(cli);
    assert!(!gui.recover_interrupted()?);
    drop(running_worker);
    assert!(gui.recover_interrupted()?);
    assert_eq!(node(&gui, cli_turn)?.status, "中断");
    assert_eq!(node(&gui, gui_turn)?.status, "运行中");
    let output: String =
        gui.db
            .query_row("SELECT body FROM events WHERE node=?", [cli_turn], |r| {
                r.get(0)
            })?;
    assert_eq!(output, "CLI event");
    gui.finish(gui_turn, Ok(("GUI result".into(), head)))?;
    Ok(())
}

#[test]
fn recovers_killed_cli_process_while_gui_stays_open() -> Result<()> {
    use std::{
        env,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };

    const CHILD_REPO: &str = "PINODE_CRASH_RECOVERY_TEST_REPO";
    const TEST: &str = "project::tests::recovers_killed_cli_process_while_gui_stays_open";
    if let Some(path) = env::var_os(CHILD_REPO) {
        let project = Project::open_cli(Path::new(&path))?;
        let task = node(&project, 2)?;
        project.start(&task, "child process", "test")?;
        thread::sleep(Duration::from_secs(15));
        return Ok(());
    }

    let dir = tempdir()?;
    repo(dir.path())?;
    let gui = Project::open(dir.path())?;
    gui.add(None, "test module")?;
    let module = gui.nodes()?.remove(0);
    gui.add(Some(&module), "task")?;
    let mut child = super::command(env::current_exe()?)
        .args(["--exact", TEST])
        .env(CHILD_REPO, dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let observed = (|| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(turn) = gui.nodes()?.into_iter().find(|n| n.kind == "Turn") {
                anyhow::ensure!(
                    turn.status == "运行中" && !gui.recover_interrupted()?,
                    "active child turn recovered early"
                );
                return Ok(turn.id);
            }
            anyhow::ensure!(
                child.try_wait()?.is_none(),
                "child exited before creating its turn"
            );
            thread::sleep(Duration::from_millis(20));
        }
        anyhow::bail!("child did not register its turn")
    })();
    let killed = child.kill();
    child.wait()?;
    let turn = observed?;
    killed?;
    assert!(gui.recover_interrupted()?);
    assert_eq!(node(&gui, turn)?.status, "中断");
    Ok(())
}

#[test]
fn running_legacy_app_keeps_exclusive_project_access() -> Result<()> {
    use fs2::FileExt;

    let dir = tempdir()?;
    repo(dir.path())?;
    let storage = dir.path().join(".git/pinode-v1");
    std::fs::create_dir(&storage)?;
    let legacy = Project::open_lock(&storage.join("workspace.lock"))?;
    FileExt::try_lock_exclusive(&legacy)?;
    assert!(Project::open(dir.path()).is_err());
    assert!(Project::open_cli(dir.path()).is_err());
    assert!(!storage.join("graph.sqlite").exists());
    drop(legacy);

    let cli = Project::open_cli(dir.path())?;
    let legacy = Project::open_lock(&storage.join("workspace.lock"))?;
    assert!(FileExt::try_lock_exclusive(&legacy).is_err());
    drop(cli);
    FileExt::try_lock_exclusive(&legacy)?;
    Ok(())
}

#[test]
fn concurrent_subtask_and_turn_cannot_both_use_the_same_leaf() -> Result<()> {
    use std::sync::Barrier;

    let dir = tempdir()?;
    repo(dir.path())?;
    let gui = Project::open(dir.path())?;
    let cli = Project::open_cli(dir.path())?;
    gui.add(None, "test module")?;
    let module = gui.nodes()?.remove(0);
    let task = node(&gui, gui.add(Some(&module), "shared leaf")?)?;
    let barrier = Barrier::new(2);
    let (subtask, turn) = std::thread::scope(|scope| {
        let ready = &barrier;
        let leaf = &task;
        let worker = scope.spawn(move || {
            ready.wait();
            cli.start(leaf, "run task", "test")
        });
        barrier.wait();
        (gui.add(Some(&task), "nested task"), worker.join().unwrap())
    });
    assert_ne!(subtask.is_ok(), turn.is_ok());
    assert_eq!(
        gui.nodes()?
            .iter()
            .filter(|n| n.parent == Some(task.id))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn captures_exact_context_and_explicit_decisions_by_scope() -> Result<()> {
    use ContextSourceKind::{Ancestor, ModuleDecision, ModuleRule, TaskDecision};

    let dir = tempdir()?;
    let base = repo(dir.path())?;
    let project = Project::open(dir.path())?;
    project.add(None, "test module")?;
    let module = project.nodes()?.remove(0);
    let other_module = node(&project, project.add(None, "separate module")?)?;
    let task = node(&project, project.add(Some(&module), "combat")?)?;
    let other_task = node(&project, project.add(Some(&module), "audio")?)?;
    let outside_task = node(&project, project.add(Some(&other_module), "lighting")?)?;
    project.save_decision(module.id, " shared rule ", DecisionScope::Module)?;
    assert!(
        project
            .save_decision(module.id, "bad scope", DecisionScope::Task)
            .is_err()
    );

    let (left, _, _) = project.start(&task, "left", "runner")?;
    let (right, _, _) = project.start(&task, "right", "runner")?;
    assert!(
        project
            .save_decision(left, "unfinished decision", DecisionScope::Task)
            .is_err()
    );
    project.finish(left, Ok(("left side only".into(), base.clone())))?;
    let right_reply = format!("{} excluded tail", "字".repeat(2400));
    project.finish(right, Ok((right_reply, base)))?;
    project.save_decision(left, " task choice\nline two ", DecisionScope::Task)?;

    let request = "  next requirement\nwith trailing space  \n";
    let (turn, _, exact_input) = project.start(&node(&project, right)?, request, "runner")?;
    let original = project.turn_context(turn)?;
    assert_eq!(original.input, exact_input);
    assert!(original.input.ends_with(request));
    assert!(!original.input.contains("left side only"));
    assert!(!original.input.contains("excluded tail"));
    let sources = original.sources.context("missing sources")?;
    let fragments: String = sources.iter().map(|source| source.text.as_str()).collect();
    assert_eq!(
        exact_input,
        format!("工程上下文\n{fragments}\n本轮要求\n{request}")
    );
    assert_eq!(
        sources
            .iter()
            .map(|source| (source.kind, source.node_id))
            .collect::<Vec<_>>(),
        [
            (ModuleRule, module.id),
            (TaskDecision, left),
            (Ancestor, module.id),
            (Ancestor, task.id),
            (Ancestor, right)
        ]
    );
    assert_eq!(sources[1].title, "left");
    assert_eq!(
        sources[1].text,
        format!("任务结论（来自 #{left}）：task choice\nline two\n")
    );
    assert!(sources[4].text.ends_with(&format!(
        "结果：{}\n[PiNode：仅保留结果的前 2400 个字符。]\n",
        "字".repeat(2400)
    )));

    let (_, _, sibling_task_input) = project.start(&other_task, "other", "runner")?;
    assert!(!sibling_task_input.contains("task choice"));
    project.save_decision(left, "promoted choice", DecisionScope::Module)?;
    let (promoted, _, promoted_input) = project.start(&other_task, "promoted", "runner")?;
    assert!(promoted_input.contains("promoted choice"));
    assert!(!promoted_input.contains("task choice"));
    let promoted_sources = project
        .turn_context(promoted)?
        .sources
        .context("missing sources")?;
    assert_eq!(promoted_sources[1].kind, ModuleDecision);
    assert_eq!(promoted_sources[1].node_id, left);
    let (_, _, outside_input) = project.start(&outside_task, "outside", "runner")?;
    assert!(!outside_input.contains("promoted choice"));
    assert!(!outside_input.contains("shared rule"));
    project.save_decision(left, "  ", DecisionScope::Module)?;
    let (_, _, after_clear) = project.start(&other_task, "cleared", "runner")?;
    assert!(!after_clear.contains("promoted choice"));

    project
        .db
        .execute("UPDATE nodes SET title='edited title' WHERE id=?", [left])?;
    drop(project);
    let reopened = Project::open(dir.path())?;
    let after = reopened.turn_context(turn)?;
    assert_eq!(after.input, exact_input);
    let after_sources = after.sources.context("missing sources after reopen")?;
    assert_eq!(after_sources[1].kind, TaskDecision);
    assert_eq!(after_sources[1].title, "left");
    assert_eq!(after_sources[1].text, sources[1].text);
    Ok(())
}

#[test]
fn opens_legacy_graph_with_exact_input_and_module_decisions() -> Result<()> {
    let dir = tempdir()?;
    let head = repo(dir.path())?;
    let storage = dir.path().join(".git/pinode-v1");
    std::fs::create_dir(&storage)?;
    let db = Connection::open(storage.join("graph.sqlite"))?;
    db.execute_batch("CREATE TABLE nodes(
        id INTEGER PRIMARY KEY, parent INTEGER REFERENCES nodes(id), kind TEXT NOT NULL,
        title TEXT NOT NULL, x REAL NOT NULL,y REAL NOT NULL,base TEXT NOT NULL,
        snapshot TEXT NOT NULL DEFAULT '',status TEXT NOT NULL DEFAULT '',route TEXT NOT NULL DEFAULT '',
        reply TEXT NOT NULL DEFAULT '',decision TEXT NOT NULL DEFAULT '',context TEXT NOT NULL DEFAULT '');")?;
    db.execute(
        "INSERT INTO nodes(id,kind,title,x,y,base) VALUES(1,'Module','legacy',0,0,?)",
        [&head],
    )?;
    db.execute(
        "INSERT INTO nodes(id,parent,kind,title,x,y,base) VALUES(2,1,'Task','previous task',0,0,?)",
        [&head],
    )?;
    db.execute(
        "INSERT INTO nodes(id,parent,kind,title,x,y,base,status,decision,context)
        VALUES(3,2,'Turn','previous turn',0,0,?,'已完成','legacy choice','original runner input')",
        [&head],
    )?;
    drop(db);

    let project = Project::open(dir.path())?;
    let legacy = project.turn_context(3)?;
    assert_eq!(legacy.input, "original runner input");
    assert!(legacy.sources.is_none());
    assert_eq!(node(&project, 3)?.decision_scope, DecisionScope::Module);
    let task = node(
        &project,
        project.add(Some(&node(&project, 1)?), "new task")?,
    )?;
    let (new_turn, _, input) = project.start(&task, "new", "runner")?;
    assert!(input.contains("legacy choice"));
    let sources = project
        .turn_context(new_turn)?
        .sources
        .context("no new sources in legacy graph")?;
    assert_eq!(sources[0].kind, ContextSourceKind::ModuleDecision);
    assert_eq!(sources[0].node_id, 3);
    Ok(())
}

#[test]
fn failed_provenance_write_leaves_no_turn() -> Result<()> {
    let dir = tempdir()?;
    repo(dir.path())?;
    let project = Project::open(dir.path())?;
    project.add(None, "test module")?;
    let module = project.nodes()?.remove(0);
    let task = node(&project, project.add(Some(&module), "combat")?)?;
    project.db.execute_batch(
        "CREATE TRIGGER reject_source BEFORE INSERT ON turn_context_sources
        BEGIN SELECT RAISE(ABORT, 'failed source write'); END;",
    )?;
    assert!(project.start(&task, "first", "runner").is_err());
    assert_eq!(project.nodes()?.len(), 2);
    Ok(())
}

#[test]
fn long_branch_keeps_recent_turns_and_adopted_sources_within_context_budget() -> Result<()> {
    let dir = tempdir()?;
    let head = repo(dir.path())?;
    let project = Project::open(dir.path())?;
    project.add(None, "test module")?;
    let module = project.nodes()?.remove(0);
    project.save_decision(module.id, "module-wide rule", DecisionScope::Module)?;
    let task = node(&project, project.add(Some(&module), "combat")?)?;
    let mut parent = task.clone();
    let mut id = 0;
    let mut first = 0;
    for index in 0..12 {
        (id, _, _) = project.start(&parent, &format!("instruction {index}"), "runner")?;
        let reply = format!("original reply {index}: {}", "字".repeat(2250));
        project.finish(id, Ok((reply, head.clone())))?;
        if index == 0 {
            first = id;
            project.save_decision(
                first,
                "earlier decision, still relevant",
                DecisionScope::Task,
            )?;
        }
        parent = node(&project, id)?;
    }

    let request = "next requirement";
    let (new_turn, _, input) = project.start(&parent, request, "runner")?;
    let snapshot = project.turn_context(new_turn)?;
    assert_eq!(snapshot.input, input);
    let sources = snapshot.sources.context("missing provenance")?;
    let included: String = sources.iter().map(|source| source.text.as_str()).collect();
    assert!(included.len() <= super::CONTEXT_LIMIT);
    assert_eq!(
        input,
        format!("工程上下文\n{included}\n本轮要求\n{request}")
    );
    assert!(included.contains("original reply 11:"));
    assert!(included.contains("original reply 10:"));
    assert!(!included.contains("original reply 0:"));
    assert!(included.contains("module-wide rule"));
    assert!(included.contains("earlier decision, still relevant"));
    assert!(included.contains("已截断此来源的文本"));
    assert!(
        sources
            .iter()
            .any(|source| source.kind == ContextSourceKind::Ancestor && source.node_id == id)
    );
    assert!(sources.iter().any(|source| source.kind == ContextSourceKind::TaskDecision && source.node_id == first));
    let notice = sources.last().context("missing context notice")?;
    assert_eq!(notice.kind, ContextSourceKind::BudgetNotice);
    assert!(notice.text.contains("已省略"));
    Ok(())
}
