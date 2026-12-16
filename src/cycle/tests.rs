use super::*;
use crate::project::snapshot;
use tempfile::tempdir;

fn act(p: &Project, action: Action) -> Result<Plan> {
    dispatch(
        p,
        action,
        Arc::new(AtomicBool::new(false)),
        &mpsc::channel().0,
    )
}
fn spec(test: &str, review: bool) -> Spec {
    Spec {
        module: "定价".into(),
        goal: format!("用户可以验证 {test}"),
        test: test.into(),
        review,
    }
}

#[test]
fn progress() -> Result<()> {
    let tmp = tempdir()?;
    git(tmp.path(), &["init"])?;
    snapshot(tmp.path())?;
    let p = Project::open_cli(tmp.path())?;
    let mut plan = act(&p, Action::Add(spec("price", false)))?;
    assert_eq!(plan.progress(), "已交付 0 / 1");
    plan.add(&p, spec("balance", true))?;
    plan.versions[0].state = State::Delivered;
    plan.versions[1].state = State::Reviewing;
    assert_eq!(plan.progress(), "已交付 1 / 2");
    plan.versions[1].state = State::Delivered;
    assert_eq!(plan.progress(), "已交付 2 / 2");
    Ok(())
}

#[test]
fn issue_boards_follow_module_ids_and_group_only_created_issues() -> Result<()> {
    let tmp = tempdir()?;
    git(tmp.path(), &["init"])?;
    snapshot(tmp.path())?;
    let p = Project::open_cli(tmp.path())?;
    let mut plan = Plan::default();
    for (issue, state) in [
        (Some(20), State::Delivered),
        (None, State::Blocked),
        (Some(22), State::Reviewing),
        (Some(23), State::NeedsChange),
        (Some(24), State::NeedsChange),
        (None, State::Delivered),
        (Some(26), State::Working),
    ] {
        plan.add(&p, spec("price", false))?;
        let v = plan.versions.last_mut().unwrap();
        v.issue = issue;
        v.state = state;
    }
    let module = plan.versions[0].node;
    plan.versions[6].node = 99;
    let boards = plan.issue_boards();
    assert_eq!(boards.progress(module), (1, 4));
    assert_eq!(boards.progress(99), (0, 1));
    assert_eq!(boards.owner(26), Some(99));
    assert_eq!(boards.owner(21), None);
    assert!(boards.groups(100).is_empty());
    let groups = boards.groups(module);
    assert_eq!(
        groups.iter().map(|g| g.state).collect::<Vec<_>>(),
        [State::NeedsChange, State::Reviewing, State::Delivered]
    );
    assert_eq!(groups[0].issues[0].id, 23);
    assert_eq!(groups[0].issues[1].version, 5);
    Ok(())
}

#[test]
fn blocked_is_not_a_product_failure() {
    assert!(matches!(
        classify(true, "running 0 tests", "price"),
        Verdict::Blocked
    ));
    assert!(matches!(
        classify(false, "compile error", "price"),
        Verdict::Blocked
    ));
    assert!(matches!(
        classify(true, "test price ... ignored", "price"),
        Verdict::Blocked
    ));
    assert!(matches!(
        classify(true, "test price ... ok\ntest price ... ok", "price"),
        Verdict::Blocked
    ));
    assert!(matches!(
        classify(true, "test price ... ok", "price"),
        Verdict::Pass
    ));
    assert!(matches!(
        classify(false, "test price ... FAILED", "price"),
        Verdict::Fail
    ));
}

#[test]
fn reschedule_and_recover_without_replaying_a_write() -> Result<()> {
    let tmp = tempdir()?;
    git(tmp.path(), &["init"])?;
    snapshot(tmp.path())?;
    let p = Project::open_cli(tmp.path())?;
    act(&p, Action::Add(spec("price", false)))?;
    act(&p, Action::Add(spec("balance", false)))?;
    let mut plan = act(&p, Action::Defer(1, "等待价格规则".into()))?;
    assert_eq!(plan.current().unwrap().id, 2);
    assert_eq!(plan.versions[1].history[0].body, "等待价格规则");
    plan.versions[0].state = State::Working;
    plan.save(&p.db)?;
    assert!(act(&p, Action::Patch(2, "unused".into())).is_err());
    let restored = Plan::load(&p)?;
    assert_eq!(restored.current().unwrap().state, State::Interrupted);
    assert_eq!(restored.versions[0].history.last().unwrap().event, "中断");
    assert_eq!(p.nodes()?.len(), 1);
    Ok(())
}

#[test]
fn end_to_end_release_queue() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    git(root, &["init"])?;
    fs::create_dir(root.join("src"))?;
    fs::write(root.join(".gitignore"), "/target/\n")?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname=\"tiny\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )?;
    fs::write(
        root.join("Cargo.lock"),
        "version = 3\n\n[[package]]\nname = \"tiny\"\nversion = \"0.1.0\"\n",
    )?;
    let src = root.join("src/lib.rs");
    fs::write(
        &src,
        "pub const PRICE: u8 = 1;\n#[test] fn price(){assert_eq!(PRICE, 2)}\n#[test] fn balance(){assert!(PRICE > 0)}\n",
    )?;
    snapshot(root)?;
    let p = Project::open_cli(root)?;
    act(&p, Action::Add(spec("balance", false)))?;
    act(&p, Action::Add(spec("missing", true)))?;
    act(&p, Action::Add(spec("balance", false)))?;
    let plan = act(&p, Action::Check)?;
    assert_eq!(plan.versions[0].state, State::Delivered, "{plan:?}");
    assert_eq!(plan.versions[1].state, State::Blocked);
    assert_eq!(plan.versions[2].state, State::Planned);
    assert_eq!(p.nodes()?.len(), 1);
    act(&p, Action::Correct(2, "price".into()))?;
    let failed = act(&p, Action::Check)?;
    assert_eq!(failed.versions[1].state, State::NeedsChange, "{failed:?}");
    let issue = failed.versions[1].issue.unwrap();
    let original = fs::read(&src)?;
    fs::write(&src, "// unrelated edit")?;
    let stale = act(&p, Action::Patch(2, "unused".into())).unwrap_err();
    assert!(stale.to_string().contains("新改动"));
    fs::write(&src, original)?;
    assert!(act(&p, Action::Confirm(2)).is_err());
    drop(p);
    let p = Project::open_cli(root)?;
    assert_eq!(act(&p, Action::Check)?.versions[1].issue, Some(issue));
    assert_eq!(p.nodes()?.len(), 2);
    let patch = tmp.path().join("target/price.patch");
    fs::write(
        &patch,
        "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,2 +1,2 @@\n-pub const PRICE: u8 = 1;\n+pub const PRICE: u8 = 2;\n #[test] fn price(){assert_eq!(PRICE, 2)}\n",
    )?;
    assert!(act(&p, Action::Patch(1, patch.clone())).is_err());
    let accepted = act(&p, Action::Patch(2, patch))?;
    assert_eq!(accepted.versions[1].state, State::Reviewing, "{accepted:?}");
    assert_eq!(accepted.versions[2].state, State::Planned);
    fs::write(root.join("a.txt"), "changed")?;
    assert!(act(&p, Action::Confirm(2)).is_err());
    act(&p, Action::Check)?;
    let end = act(&p, Action::Confirm(2))?;
    assert!(end.current().is_none());
    assert_eq!(p.nodes()?[1].status, "已交付");
    assert_eq!(git(root, &["diff", "--cached", "--name-only"])?, "");
    Ok(())
}
