//! `flow commit`: what a stopped run changed goes on its branch, and comes off
//! again before the run goes on.

use super::*;

/// Lets a commit be made in the product and in the copies of it.
pub(super) fn identify(lab: &Lab) -> Result<()> {
    let product = lab.path("product");
    for (key, value) in [
        ("user.name", "Weft"),
        ("user.email", "weft@localhost"),
        ("commit.gpgsign", "false"),
    ] {
        git(&product, &["config", key, value])?;
    }
    Ok(())
}

fn commit_step(reads: &str) -> Value {
    json!({"id":"commit","title":"提交","kind":"command","reads":[reads],
        "run":["stage","commit"],"writes":true})
}

/// The workflow's own commit step, and a check that fails until the lab holds a
/// file named `ok`.
fn commands(lab: &Lab) -> Result<()> {
    lab.redefine(|w| {
        w["commands"]["stage"] = json!(["git", "add", "-A"]);
        w["commands"]["commit"] = json!(["git", "commit", "-m", "by the workflow"]);
        w["commands"]["probe"] = json!(["node", "-e",
            "process.exit(require('fs').existsSync('../../../../ok') ? 0 : 1)"]);
    })
}

fn greeting(text: &str) -> Reply {
    Reply::Call("write", json!({"path":"greeting.txt","content":text}))
}

fn head(dir: &Path) -> Result<String> {
    git(dir, &["rev-parse", "HEAD"])
}

fn subjects(dir: &Path, base: &str) -> Result<String> {
    git(dir, &["log", "--format=%s", &format!("{base}..HEAD")])
}

#[test]
fn a_stopped_run_is_committed_and_the_commit_comes_off_when_it_goes_on() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["probe"]},
        commit_step("check.log"),
    ]))?;
    commands(&lab)?;
    identify(&lab)?;
    write(&lab.path("product/.gitignore"), "secret.log\n")?;
    git(&lab.path("product"), &["add", "-A"])?;
    git(&lab.path("product"), &["commit", "-qm", "ignore"])?;
    lab.script([
        greeting("hello\n"),
        Reply::Call("write", json!({"path":"secret.log","content":"x"})),
        deliver(),
    ]);
    let run = lab.start(3)?;
    let base = run["run"]["base"].as_str().context("base")?.to_owned();
    let copy = lab.path("home/runs/1/product");
    assert_eq!(head(&copy)?, base);

    let out = lab.invoke(&["commit", "1", "--message", "先存一版"], 0)?;
    assert_eq!(out["commit"], head(&copy)?.as_str());
    assert_eq!(git(&copy, &["rev-parse", "weft/run-1"])?, head(&copy)?);
    assert_eq!(subjects(&copy, &base)?, "先存一版");
    assert_eq!(
        git(&copy, &["diff", "--name-only", &base, "HEAD"])?,
        "greeting.txt"
    );
    assert!(copy.join("secret.log").exists());
    assert_eq!(git(&copy, &["status", "--porcelain"])?, "");
    // Nothing new: no empty commit.
    assert_eq!(lab.invoke(&["commit", "1"], 0)?["commit"], Value::Null);
    assert_eq!(subjects(&copy, &base)?, "先存一版");
    assert!(lab.text(&["commit", "1"])?.contains("没有可提交"));

    // A second one on top; going on takes both off and keeps the files.
    write(&copy.join("extra.txt"), "by hand")?;
    lab.invoke(&["commit", "1"], 0)?;
    assert_eq!(subjects(&copy, &base)?, "Weft 运行 #1 的改动\n先存一版");
    lab.invoke(&["resume", "1"], 3)?;
    assert_eq!(head(&copy)?, base);
    assert_eq!(
        git(&copy, &["status", "--porcelain"])?,
        " M greeting.txt\n?? extra.txt"
    );

    lab.invoke(&["commit", "1"], 0)?;
    write(&lab.path("ok"), "")?;
    assert_eq!(lab.invoke(&["resume", "1"], 0)?["run"]["status"], "完成");
    assert_eq!(subjects(&copy, &base)?, "by the workflow");
    assert_eq!(git(&copy, &["show", "HEAD:greeting.txt"])?, "hello");
    assert_eq!(git(&copy, &["status", "--porcelain"])?, "");
    Ok(())
}

#[test]
fn rerun_drops_the_commit_made_by_hand_but_not_one_it_does_not_know() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["probe"]},
        commit_step("check.log"),
    ]))?;
    commands(&lab)?;
    identify(&lab)?;
    lab.script([greeting("hello\n"), deliver()]);
    let run = lab.start(3)?;
    let base = run["run"]["base"].as_str().context("base")?.to_owned();
    let copy = lab.path("home/runs/1/product");

    // Back to the step it stopped at: the files stay.
    lab.invoke(&["commit", "1"], 0)?;
    lab.invoke(&["rerun", "1", "check"], 3)?;
    assert_eq!(head(&copy)?, base);
    assert_eq!(git(&copy, &["show", ":greeting.txt"])?, "before");
    assert_eq!(fs::read_to_string(copy.join("greeting.txt"))?, "hello\n");

    // A commit of the user's own on top is checked as before.
    lab.invoke(&["commit", "1"], 0)?;
    git(&copy, &["commit", "-q", "--allow-empty", "-m", "own"])?;
    let own = head(&copy)?;
    let error = lab.invoke(&["rerun", "1", "implement"], 1)?;
    assert!(error["error"].as_str().context("error")?.contains("提交或暂存区已改变"));
    assert_eq!(head(&copy)?, own);
    git(&copy, &["reset", "-q", "--soft", "HEAD^"])?;

    lab.script([greeting("hi\n"), deliver()]);
    lab.invoke(&["rerun", "1", "implement"], 3)?;
    assert_eq!(head(&copy)?, base);
    assert_eq!(fs::read_to_string(copy.join("greeting.txt"))?, "hi\n");
    write(&lab.path("ok"), "")?;
    assert_eq!(lab.invoke(&["resume", "1"], 0)?["run"]["status"], "完成");
    assert_eq!(subjects(&copy, &base)?, "by the workflow");
    Ok(())
}

#[test]
fn a_run_waiting_for_approval_is_committed_and_approved() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"approve","title":"确认","kind":"human","reads":["implement.changes"]},
        commit_step("approve.comment"),
    ]))?;
    commands(&lab)?;
    identify(&lab)?;
    lab.script([greeting("hello\n"), deliver()]);
    let run = lab.start(3)?;
    let base = run["run"]["base"].as_str().context("base")?.to_owned();
    let copy = lab.path("home/runs/1/product");

    lab.invoke(&["commit", "1"], 0)?;
    assert_eq!(subjects(&copy, &base)?, "Weft 运行 #1 的改动");
    let run = lab.invoke(&["decide", "1", "pass"], 0)?;
    assert_eq!(run["run"]["status"], "完成");
    assert_eq!(subjects(&copy, &base)?, "by the workflow");
    Ok(())
}

#[test]
fn a_running_run_is_not_committed() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"slow","title":"慢","kind":"command","run":["slow"]},
    ]))?;
    identify(&lab)?;
    let mut child = lab.start_slow("1", "slow")?;
    let copy = lab.path("home/runs/1/product");
    write(&copy.join("half.txt"), "half")?;
    let base = head(&copy)?;
    let error = lab.invoke(&["commit", "1"], 1)?;
    assert!(error["error"].as_str().context("error")?.contains("正在执行"), "{error}");
    assert_eq!(head(&copy)?, base);
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    Ok(())
}
