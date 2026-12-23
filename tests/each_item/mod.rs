//! Loops over a list: command steps driven by one script, so what each did is
//! told by files, and agent steps by the scripted model.

use super::*;

/// What the commands of the loop do. Files beside it say how: `list.txt` is the
/// list, `verdicts-ITEM` holds "score exit-code" lines taken one a check, and
/// `hang-ITEM` makes `make` wait once.
const TOOL: &str = r#"
const fs = require('fs'), path = require('path'), cp = require('child_process');
const [, , action, a, b] = process.argv;
const lab = n => path.join(__dirname, n);
const read = f => fs.existsSync(f) ? fs.readFileSync(f, 'utf8') : '';
const item = () => read(a).trim();
if (action === 'list') fs.writeFileSync(a, read(lab('list.txt')));
if (action === 'make') {
    const hang = lab('hang-' + item());
    if (fs.existsSync(hang)) {
        fs.unlinkSync(hang);
        fs.writeFileSync('../started', '');
        setTimeout(() => process.exit(1), 45000);
    } else {
        fs.appendFileSync(item() + '.txt', 'made\n');
    }
}
if (action === 'check') {
    const file = lab('verdicts-' + item());
    const lines = read(file).split('\n').filter(Boolean);
    const [score, code] = (lines.shift() || '1 0').split(' ');
    fs.writeFileSync(file, lines.join('\n'));
    fs.writeFileSync(b, score);
    process.exit(Number(code));
}
if (action === 'commit') {
    cp.execSync('git add -A');
    cp.execSync('git -c user.name=W -c user.email=w@localhost -c commit.gpgsign=false '
        + 'commit --allow-empty -m "' + item() + '"');
}
if (action === 'finish') {
    const file = lab('finish');
    const code = Number(read(file) || 0);
    fs.writeFileSync(file, '0');
    process.exit(code);
}
"#;

fn step(id: &str, reads: &[&str], run: &str) -> Value {
    json!({"id":id,"title":id,"kind":"command","reads":reads,"run":[run]})
}

/// plan lists, then for each item make, check and commit; done follows.
fn nodes() -> Value {
    let mut plan = step("plan", &[], "list");
    plan["gives"] = json!({"items":{"list":"物件"}});
    let mut make = step("make", &["run.item"], "make");
    make["writes"] = json!(true);
    let mut check = step("check", &["run.item", "make.log"], "check");
    check["gives"] = json!({"score":{"number":"分"}});
    check["on_fail"] =
        json!({"goto":"make","max":1,"send":["check.log"],"keep_best":{"by":"score"}});
    let mut commit = step("commit", &["run.item", "check.log"], "commit");
    commit["each"] = json!({"list":"plan.items","goto":"make"});
    json!([plan, make, check, commit, step("done", &["commit.log"], "finish")])
}

fn lab(nodes: Value) -> Result<Lab> {
    let lab = Lab::new(nodes)?;
    let tool = lab.path("tool.js");
    write(&tool, TOOL)?;
    write(&lab.path("list.txt"), "chair\n\ntable\nlamp\n")?;
    let file = lab.path("workflow/workflow.json");
    let mut workflow: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    for (name, args) in [
        ("list", vec!["{plan.items}"]),
        ("make", vec!["{run.item}"]),
        ("check", vec!["{run.item}", "{check.score}"]),
        ("commit", vec!["{run.item}"]),
        ("finish", vec![]),
    ] {
        let mut argv = vec!["node".to_owned(), tool.display().to_string(), name.to_owned()];
        argv.extend(args.into_iter().map(str::to_owned));
        workflow["commands"][name] = json!(argv);
    }
    write(&file, &workflow.to_string())?;
    Ok(lab)
}

/// Every step begun, as `node` or `node:item`, superseded ones included.
fn trail(lab: &Lab) -> Result<Vec<String>> {
    let shown = lab.invoke(&["show", "1", "--events"], 0)?;
    let mut steps: Vec<(i64, String)> = Vec::new();
    for event in shown["events"].as_array().context("events")? {
        let id = event["step"].as_i64().context("step")?;
        match event["kind"].as_str() {
            Some("step_start") => steps.push((
                id,
                event["payload"]["node"].as_str().context("node")?.to_owned(),
            )),
            Some("item") => {
                let (_, name) = steps
                    .iter_mut()
                    .find(|(step, _)| *step == id)
                    .context("item")?;
                let index = event["payload"]["index"].as_u64().context("index")?;
                *name = format!("{name}:{index}");
            }
            _ => {}
        }
    }
    steps.sort_by_key(|(id, _)| *id);
    Ok(steps.into_iter().map(|(_, name)| name).collect())
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// Every step of one item.
fn passed(index: usize) -> String {
    format!("make:{index} check:{index} commit:{index} ")
}

fn steps_of(lab: &Lab, node: &str) -> Result<Vec<Value>> {
    let shown = lab.invoke(&["show", "1", node], 0)?;
    Ok(shown["steps"].as_array().context("steps")?.clone())
}

fn commits(lab: &Lab) -> Result<String> {
    git(
        &lab.path("product"),
        &["log", "--reverse", "--format=%s", "HEAD..weft/run-1"],
    )
}

#[test]
fn each_item_is_reworked_counted_and_kept_on_its_own() -> Result<()> {
    let lab = lab(nodes())?;
    write(&lab.path("verdicts-chair"), "7 1\n8 0")?;
    write(&lab.path("verdicts-table"), "5 1\n3 1\n9 0")?;

    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "回边用完");
    let so_far = "plan make:1 check:1 make:1 check:1 commit:1 make:2 check:2 make:2 check:2";
    assert_eq!(trail(&lab)?, words(so_far));
    assert_eq!(run["nodes"][2]["loops"], json!({"used": 1, "allowed": 1}));
    assert_eq!(run["nodes"][2]["latest"]["item"]["text"], "table");
    assert!(lab.text(&["show", "1"])?.contains("第 2/3 项 · table"));
    // The worse second round was undone to the first of this item, and the
    // commit of the item before stands.
    let copy = lab.path("home/runs/1/product");
    assert_eq!(fs::read_to_string(copy.join("table.txt"))?.lines().count(), 1);
    assert_eq!(commits(&lab)?, "chair");

    let run = lab.invoke(&["resume", "1", "--more", "1"], 0)?;
    let all = format!("{so_far} make:2 check:2 commit:2 {}done", passed(3));
    assert_eq!(trail(&lab)?, words(&all));
    assert_eq!(run["nodes"][2]["loops"], json!({"used": 0, "allowed": 1}));
    assert_eq!(commits(&lab)?, "chair\ntable\nlamp");

    // Each step was handed its own item, and was sent back only what the same
    // item had made.
    let checks = steps_of(&lab, "check")?;
    for made in steps_of(&lab, "make")? {
        let inputs = made["inputs"].as_array().context("inputs")?;
        for input in inputs {
            if input["name"] == "run.item" {
                let text = fs::read_to_string(input["path"].as_str().context("path")?)?;
                assert_eq!(made["item"]["text"], text.as_str());
            }
            if input["feedback"] == true {
                let from = checks
                    .iter()
                    .find(|s| s["id"] == input["from_step"])
                    .context("打回来源")?;
                assert_eq!(from["item"]["index"], made["item"]["index"]);
            }
        }
    }
    Ok(())
}

/// Waits for a command to say it is hanging.
fn hanging(lab: &Lab) -> Result<()> {
    let started = lab.path("home/runs/1/started");
    let since = Instant::now();
    while !started.exists() {
        ensure!(since.elapsed() < Duration::from_secs(30), "没有开始");
        thread::sleep(Duration::from_millis(50));
    }
    Ok(fs::remove_file(started)?)
}

#[test]
fn a_killed_or_stopped_loop_goes_on_with_the_same_item() -> Result<()> {
    let lab = lab(nodes())?;
    write(&lab.path("hang-table"), "")?;
    let mut child = lab.command(&START).stdout(Stdio::null()).spawn()?;
    hanging(&lab)?;
    child.kill()?;
    child.wait()?;
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["wait"], "中断");

    write(&lab.path("hang-lamp"), "")?;
    let mut child = lab.command(&["resume", "1"]).stdout(Stdio::null()).spawn()?;
    hanging(&lab)?;
    lab.invoke(&["stop", "1"], 0)?;
    child.wait()?;
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["status"], "已停止");

    lab.invoke(&["resume", "1"], 0)?;
    let all = format!(
        "plan {}make:2 {}make:3 {}done",
        passed(1),
        passed(2),
        passed(3)
    );
    assert_eq!(trail(&lab)?, words(&all));
    assert_eq!(commits(&lab)?, "chair\ntable\nlamp");
    Ok(())
}

#[test]
fn a_rerun_stays_on_the_item_and_a_new_list_starts_over() -> Result<()> {
    let lab = lab(nodes())?;
    // The check of the second item cannot test, so commit has not run for it.
    write(&lab.path("verdicts-table"), "0 75")?;
    lab.start(3)?;
    let so_far = format!("plan {}make:2 check:2", passed(1));
    let copy = lab.path("home/runs/1/product");
    let state = || -> Result<_> {
        Ok((
            lab.invoke(&["show", "1", "--events"], 0)?,
            git(&copy, &["rev-parse", "HEAD"])?,
            git(&copy, &["status", "--porcelain"])?,
        ))
    };
    let before = state()?;
    let refused = lab.command(&["rerun", "1", "commit"]).output()?;
    assert_eq!(refused.status.code(), Some(1));
    let said = String::from_utf8_lossy(&[refused.stdout, refused.stderr].concat()).into_owned();
    for part in ["第 2/3 项", "table", "这一项可以重跑：make、check"] {
        assert!(said.contains(part), "缺 {part}：{said}");
    }
    let after = state()?;
    assert_eq!(before.0["events"], after.0["events"]);
    assert_eq!((before.1, before.2), (after.1, after.2));

    // Redoing the start of the loop redoes the item at hand.
    lab.invoke(&["rerun", "1", "make"], 0)?;
    let done = format!("{so_far} make:2 check:2 commit:2 {}done", passed(3));
    assert_eq!(trail(&lab)?, words(&done));
    // Once the list is through, the last item is the one redone.
    lab.invoke(&["rerun", "1", "check"], 0)?;
    let redone = format!("{done} check:3 commit:3 done");
    assert_eq!(trail(&lab)?, words(&redone));

    write(&lab.path("list.txt"), "desk\nbed\n")?;
    lab.invoke(&["rerun", "1", "plan"], 0)?;
    let again = format!("{redone} plan {}{}done", passed(1), passed(2));
    assert_eq!(trail(&lab)?, words(&again));
    assert_eq!(commits(&lab)?, "desk\nbed");
    Ok(())
}

#[test]
fn sending_the_run_back_above_the_loop_starts_the_list_over() -> Result<()> {
    let mut all = nodes();
    all[4]["on_fail"] = json!({"goto":"plan","max":1});
    let lab = lab(all)?;
    write(&lab.path("finish"), "1")?;
    write(&lab.path("verdicts-chair"), "1 1")?;
    let run = lab.start(0)?;
    let first = format!("plan make:1 check:1 {}{}{}done", passed(1), passed(2), passed(3));
    let second = format!("plan {}{}{}done", passed(1), passed(2), passed(3));
    assert_eq!(trail(&lab)?, words(&format!("{first} {second}")));
    assert_eq!(run["nodes"][2]["loops"], json!({"used": 0, "allowed": 1}));
    Ok(())
}

#[test]
fn a_run_ended_inside_the_list_is_rerun_on_that_item() -> Result<()> {
    let mut all = nodes();
    all[3] = json!({"id":"commit","title":"commit","kind":"agent","reads":["run.item","check.log"],
        "gives":{"go":{"choices":["next","stop"],"about":"去留"},"why":"理由"},
        "end":{"when":"go","is":["stop"],"reason":"why"},
        "each":{"list":"plan.items","goto":"make"}});
    all[4] = step("done", &["commit.why"], "finish");
    let lab = lab(all)?;
    let said = |go: &str| Reply::Call("deliver", json!({"go": go, "why": "好"}));
    lab.script([said("next"), said("stop")]);
    assert_eq!(lab.start(0)?["run"]["status"], "完成");
    let ended = format!("plan {}{}", passed(1), passed(2));
    assert_eq!(trail(&lab)?, words(&ended));

    lab.script([said("stop")]);
    lab.invoke(&["rerun", "1", "commit"], 0)?;
    let again = format!("{ended} commit:2");
    assert_eq!(trail(&lab)?, words(&again));

    // No longer ending, the list goes on.
    lab.script([said("next"), said("next")]);
    lab.invoke(&["rerun", "1", "make"], 0)?;
    let all = format!("{again} {}{}done", passed(2), passed(3));
    assert_eq!(trail(&lab)?, words(&all));
    Ok(())
}

#[test]
fn a_person_confirms_each_item() -> Result<()> {
    let mut all = nodes();
    all[3] = json!({"id":"commit","title":"commit","kind":"human","reads":["run.item","check.log"],
        "on_fail":{"goto":"make","max":1},"each":{"list":"plan.items","goto":"make"}});
    all[4] = step("done", &["commit.comment"], "finish");
    let lab = lab(all)?;
    assert_eq!(lab.start(3)?["run"]["wait"], "确认");
    let pass = ["decide", "1", "pass"];
    assert_eq!(lab.invoke(&pass, 3)?["run"]["wait"], "确认");
    lab.invoke(&["decide", "1", "reject", "--note", "重做"], 3)?;
    lab.invoke(&pass, 3)?;
    lab.invoke(&pass, 0)?;
    let seen = format!("plan {}{}make:2 check:2 commit:2 {}done", passed(1), passed(2), passed(3));
    assert_eq!(trail(&lab)?, words(&seen));
    Ok(())
}

#[test]
fn an_agent_lists_the_items_and_is_told_which_one_it_is_on() -> Result<()> {
    let nodes = json!([
        {"id":"plan","title":"清单","kind":"agent","reads":["run.requirement"],
         "gives":{"items":{"list":"物件"}}},
        {"id":"make","title":"做","kind":"agent","reads":["run.item"],"gives":{"note":"说明"},
         "each":{"list":"plan.items","goto":"make"}},
    ]);
    let lab = Lab::new(nodes.clone())?;
    let deliver = |value: Value| Reply::Call("deliver", value);
    lab.script([
        deliver(json!({"items": ["CHAIR", "TABLE\nWIDE", " "]})),
        deliver(json!({"note": "一"})),
        deliver(json!({"note": "二"})),
    ]);
    lab.start(0)?;
    let list = steps_of(&lab, "plan")?[0]["outputs"][0]["text"].clone();
    assert_eq!(list, "CHAIR\nTABLE WIDE");
    let asked: Vec<_> = lab.requests.lock().unwrap().iter().map(Value::to_string).collect();
    assert!(asked[1].contains("第 1/2 项") && asked[1].contains("CHAIR"));
    assert!(!asked[1].contains("TABLE"));
    assert!(asked[2].contains("第 2/2 项") && asked[2].contains("TABLE WIDE"));
    assert!(!asked[2].contains("CHAIR"));

    let lab = Lab::new(nodes)?;
    lab.script([deliver(json!({"items": []}))]);
    let run = lab.start(3)?;
    assert_eq!(run["nodes"][0]["latest"]["reason"], "清单 items 是空的");
    Ok(())
}

#[test]
fn an_empty_or_missing_list_from_a_command_says_why() -> Result<()> {
    let lab = lab(nodes())?;
    write(&lab.path("list.txt"), "\n \n")?;
    let run = lab.start(3)?;
    assert_eq!(run["run"]["wait"], "中断");
    let reason = run["nodes"][0]["latest"]["reason"].to_string();
    assert!(reason.contains("清单是空的"), "{reason}");
    Ok(())
}

#[test]
fn a_review_may_not_make_a_loop_depend_on_something_new_outside_it() -> Result<()> {
    let mut all = nodes();
    all[1] = json!({"id":"make","title":"make","kind":"agent","reads":["run.item"],
        "gives":{"note":"说明"}});
    all[2]["reads"] = json!(["run.item", "make.note"]);
    all[2]["on_fail"] = json!({"goto":"make","max":3});
    // A command without references that the steps before the failure use, so a
    // new step may use it too.
    all[0]["run"] = json!(["look", "list"]);
    let lab = lab(all)?;
    let file = lab.path("workflow/workflow.json");
    let mut workflow: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    workflow["replan"] = json!(true);
    workflow["commands"]["look"] = json!(["git", "--version"]);
    write(&file, &workflow.to_string())?;
    write(&lab.path("verdicts-chair"), "1 1\n1 1")?;
    // Evidence gathered before the start of the loop.
    let mut change = workflow.clone();
    change["nodes"][1]["reads"] = json!(["run.item", "look.log"]);
    let look = json!({"id":"look","title":"look","kind":"command","reads":[],"run":["look"]});
    change["nodes"].as_array_mut().context("nodes")?.insert(1, look);
    change["nodes"][2]["reads"] = json!(["run.item", "look.log"]);
    let verdict = || {
        Reply::Call(
            "deliver",
            json!({"verdict":"revise","reason":"看看","evidence":"check.log","expected":"通过",
                "change": json!({"workflow": change, "bodies": {"look":"看"}}).to_string()}),
        )
    };
    let made = || Reply::Call("deliver", json!({"note":"好"}));
    // Two failures of the first item, a refused review twice, and on.
    lab.script([made(), made(), verdict(), verdict(), made(), made(), made()]);
    lab.start(0)?;
    let versions = lab.invoke(&["versions", "1"], 0)?.to_string();
    assert!(versions.contains("循环外的新来源"), "{versions}");
    Ok(())
}
