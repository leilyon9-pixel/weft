//! `flow edit --run`: a stopped run is given a new node body or requirement and
//! goes on from there, the source workflow untouched.

use super::run_commit::identify;
use super::*;

/// A second agent step, reading what the first one did and the requirement.
fn review() -> Value {
    json!({"id":"review","title":"复查","kind":"agent",
        "reads":["run.requirement","implement.summary"],"gives":{"note":"结论"}})
}

fn noted() -> Reply {
    Reply::Call("deliver", json!({"note":"可以"}))
}

fn greeted(lab: &Lab, text: &str) {
    lab.script(greet(text));
}

fn last_request(lab: &Lab) -> String {
    lab.requests.lock().unwrap().last().unwrap().to_string()
}

fn edit_body(lab: &Lab, node: &str, body: &str, code: i32) -> Result<Value> {
    write(&lab.path("body.md"), body)?;
    lab.invoke(&["edit", node, "--run", "1", "--body", "body.md"], code)
}

fn edit_requirement(lab: &Lab, text: &str, code: i32) -> Result<Value> {
    write(&lab.path("changed.md"), text)?;
    lab.invoke(&["edit", "--run", "1", "--requirement", "changed.md"], code)
}

fn source(lab: &Lab) -> Result<(String, String)> {
    Ok((
        fs::read_to_string(lab.path("workflow/workflow.json"))?,
        fs::read_to_string(lab.path("workflow/nodes/implement.md"))?,
    ))
}

#[test]
fn a_new_body_is_what_the_rerun_step_is_given() -> Result<()> {
    let lab = Lab::new(json!([implement()]))?;
    identify(&lab)?;
    greeted(&lab, "hello\n");
    lab.start(0)?;
    let before = source(&lab)?;
    // Committed by hand first: going on still takes that off.
    lab.invoke(&["commit", "1"], 0)?;

    let out = edit_body(&lab, "implement", "NEW_BODY_TEXT", 0)?;
    assert_eq!(out["version"], 2);
    assert_eq!(out["rerun"], "implement");
    assert_eq!(out["next"], "flow rerun 1 implement");
    assert_eq!(source(&lab)?, before);
    let revisions = lab.revisions()?;
    assert_eq!(revisions[0]["source"], "用户");
    assert_eq!(revisions[0]["changes"][0], "「实现」：改了说明正文");
    assert!(revisions[0]["diff"].as_str().context("diff")?.contains("NEW_BODY_TEXT"));

    greeted(&lab, "hello again\n");
    let run = lab.invoke(&["rerun", "1", "implement"], 0)?;
    assert_eq!(run["version"], 2);
    assert!(last_request(&lab).contains("NEW_BODY_TEXT"));
    assert_eq!(source(&lab)?, before);
    Ok(())
}

#[test]
fn a_step_not_reached_yet_takes_its_new_body_on_resume() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["probe"]},
        {"id":"last","title":"收尾","kind":"agent","reads":["check.log"],"gives":{"note":"结论"}},
    ]))?;
    lab.redefine(|w| {
        w["commands"]["probe"] = json!(["node", "-e",
            "process.exit(require('fs').existsSync('../../../../ok') ? 0 : 1)"]);
    })?;
    identify(&lab)?;
    greeted(&lab, "hello\n");
    lab.start(3)?;
    lab.invoke(&["commit", "1"], 0)?;

    let out = edit_body(&lab, "last", "LAST_BODY_TEXT", 0)?;
    assert_eq!(out["rerun"], Value::Null);
    assert_eq!(out["next"], "flow resume 1");

    write(&lab.path("ok"), "")?;
    lab.script([noted()]);
    assert_eq!(lab.invoke(&["resume", "1"], 0)?["run"]["status"], "完成");
    assert!(last_request(&lab).contains("LAST_BODY_TEXT"));
    Ok(())
}

#[test]
fn a_new_requirement_is_read_from_the_first_step_that_reads_it() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"prepare","title":"准备","kind":"command","run":["version"]},
        implement(),
        review(),
    ]))?;
    greeted(&lab, "hello\n");
    lab.script([noted()]);
    lab.start(0)?;

    edit_requirement(&lab, "# 第一次改\n", 0)?;
    let out = edit_requirement(&lab, "# 换个说法\nNEW_REQUIREMENT_TEXT\n", 0)?;
    assert_eq!(out["rerun"], "implement");
    assert_eq!(out["next"], "flow rerun 1 implement");
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["requirement"], "换个说法");
    assert!(lab.text(&["show", "1"])?.contains("需求 换个说法"));
    // What the steps so far were given stays as it was.
    let kept = fs::read_to_string(lab.path("home/runs/1/requirement.md"))?;
    assert!(kept.contains("改成 hello"), "{kept}");

    greeted(&lab, "hello again\n");
    lab.script([noted()]);
    let asked = lab.requests.lock().unwrap().len();
    assert_eq!(lab.invoke(&["rerun", "1", "implement"], 0)?["run"]["status"], "完成");
    let requests = lab.requests.lock().unwrap();
    assert!(requests[asked].to_string().contains("NEW_REQUIREMENT_TEXT"));
    assert!(requests.last().context("request")?.to_string().contains("NEW_REQUIREMENT_TEXT"));
    Ok(())
}

#[test]
fn what_cannot_be_used_is_refused() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["version"]},
    ]))?;
    greeted(&lab, "hello\n");
    lab.start(0)?;
    for (node, body, why) in [
        ("implement", " \n", "不能为空"),
        ("implement", "按需求做", "没有变化"),
        ("nothing", "x", "nothing"),
        ("check", "x", "命令节点"),
    ] {
        let error = edit_body(&lab, node, body, 1)?["error"].to_string();
        assert!(error.contains(why), "{error}");
    }
    let error = edit_requirement(&lab, "\n", 1)?["error"].to_string();
    assert!(error.contains("需求是空的"), "{error}");
    assert!(lab.revisions()?.is_empty());
    assert!(!lab.path("home/runs/1/requirement-2.md").exists());
    Ok(())
}

#[test]
fn a_running_run_is_not_edited() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"slow","title":"慢","kind":"command","run":["slow"]},
        implement(),
    ]))?;
    let mut child = lab.start_slow("1", "slow")?;
    for error in [
        edit_body(&lab, "implement", "x", 1)?,
        edit_requirement(&lab, "# 别的\n", 1)?,
    ] {
        assert!(error["error"].to_string().contains("正在执行"), "{error}");
    }
    assert!(lab.revisions()?.is_empty());
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["requirement"], "换一句问候");
    assert!(!lab.path("home/runs/1/requirement-2.md").exists());
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));
    Ok(())
}
