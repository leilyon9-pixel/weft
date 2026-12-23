//! Several runs at once: each has a lock of its own.

use super::*;
use run_commit::identify;

/// A command that ends only once runs 1 and 2 have both begun it. Each notes
/// the build cache it was given.
const MEET: &str = r#"
    const fs = require('fs'), path = require('path'), lab = '../../../../';
    fs.writeFileSync(lab + 'here-' + path.basename(path.dirname(process.cwd())), process.env.LAB_CACHE);
    setInterval(() => {
        if (fs.existsSync(lab + 'here-1') && fs.existsSync(lab + 'here-2')) process.exit(0);
    }, 30);
    setTimeout(() => process.exit(1), 45000).unref();
"#;

/// Starts runs 1 and 2 together on the two products and sees both through a
/// model step that waits for the other.
fn meet(products: [&str; 2]) -> Result<Lab> {
    let mut node = implement();
    node["commands"] = json!(["meet"]);
    let lab = Lab::new(json!([node]))?;
    lab.redefine(|w| w["commands"]["meet"] = json!(["node", "-e", MEET]))?;
    if products[1] != products[0] {
        git(&lab.path("."), &["clone", "-q", products[0], products[1]])?;
    }
    let call = || Reply::Call("run_command", json!({"name": "meet"}));
    // Neither command ends before both were asked for.
    lab.script([call(), call(), deliver(), deliver()]);

    let children = products
        .map(|product| {
            let mut args = START;
            args[3] = product;
            lab.command(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
        })
        .into_iter()
        .collect::<std::io::Result<Vec<_>>>()?;
    for child in children {
        let output = child.wait_with_output()?;
        ensure!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for run in ["1", "2"] {
        let shown = lab.invoke(&["show", run, "--events"], 0)?;
        assert_eq!(shown["run"]["status"], "完成");
        assert_eq!(shown["nodes"][0]["latest"]["attempt"], 1);
        assert_eq!(shown["nodes"][0]["latest"]["status"], "通过");
    }
    Ok(lab)
}

#[test]
fn two_runs_of_one_product_execute_at_once_with_a_build_cache_each() -> Result<()> {
    let lab = meet(["product", "product"])?;
    let cache = |run: &str| fs::read_to_string(lab.path(&format!("here-{run}")));
    let mut used = [cache("1")?, cache("2")?];
    used.sort_by_key(String::len);
    let [first, second] = used;
    assert_eq!(second, first.replace("/x", "-2/x"));

    // Alone again, a run gets the warm one back.
    lab.script([Reply::Call("run_command", json!({"name": "meet"})), deliver()]);
    lab.start(0)?;
    assert_eq!(cache("3")?, first);
    Ok(())
}

#[test]
fn runs_of_different_products_execute_at_once() -> Result<()> {
    meet(["product", "other"])?;
    Ok(())
}

fn slow_node() -> Value {
    json!({"id":"slow","title":"慢","kind":"command","run":["slow"]})
}

#[test]
fn a_stopped_run_is_worked_on_while_another_executes() -> Result<()> {
    let lab = Lab::new(json!([
        implement(),
        {"id":"check","title":"检查","kind":"command","reads":["implement.changes"],"run":["has-hello"]},
    ]))?;
    identify(&lab)?;
    let wrong = || Reply::Call("write", json!({"path":"greeting.txt","content":"nope\n"}));
    lab.script([wrong(), deliver()]);
    lab.start(3)?;

    write(&lab.path("workflow/nodes/slow.md"), "慢")?;
    lab.redefine(|w| w["nodes"] = json!([slow_node()]))?;
    let mut child = lab.start_slow("2", "slow")?;

    assert!(lab.invoke(&["commit", "1"], 0)?["commit"].is_string());
    write(&lab.path("body.md"), "换个说法")?;
    lab.invoke(&["edit", "implement", "--run", "1", "--body", "body.md"], 0)?;
    lab.script([wrong(), deliver()]);
    let rerun = lab.invoke(&["rerun", "1", "implement"], 3)?;
    assert_eq!(rerun["nodes"][0]["latest"]["attempt"], 2);
    lab.invoke(&["stop", "1"], 0)?;
    let resumed = lab.invoke(&["resume", "1"], 3)?;
    assert_eq!(resumed["nodes"][1]["latest"]["attempt"], 3);

    assert_eq!(lab.invoke(&["show", "2"], 0)?["run"]["status"], "运行中");
    write(&lab.path("release"), "")?;
    assert!(child.wait()?.success());
    Ok(())
}

#[test]
fn a_run_is_executed_by_one_process_at_a_time() -> Result<()> {
    let lab = Lab::new(json!([
        slow_node(),
        {"id":"after","title":"之后","kind":"command","reads":["slow.log"],"run":["version"]},
    ]))?;
    identify(&lab)?;
    let mut child = lab.start_slow("1", "slow")?;
    for args in [&["resume", "1"][..], &["rerun", "1", "slow"], &["commit", "1"]] {
        let error = lab.invoke(args, 1)?;
        assert!(error["error"].to_string().contains("正在执行"), "{args:?} → {error}");
    }
    lab.invoke(&["stop", "1"], 0)?;
    assert_eq!(child.wait()?.code(), Some(1));

    // Two asking at once: one is turned away while the other executes.
    let resume = || lab.command(&["resume", "1"]).stdout(Stdio::null()).spawn();
    let mut both = [resume()?, resume()?];
    let started = Instant::now();
    let turned_away = loop {
        ensure!(started.elapsed() < Duration::from_secs(20), "两个都没有退出");
        let mut ended = None;
        for (index, child) in both.iter_mut().enumerate() {
            if child.try_wait()?.is_some() {
                ended = Some(index);
            }
        }
        if let Some(index) = ended {
            break index;
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(both[turned_away].wait()?.code(), Some(1));
    write(&lab.path("release"), "")?;
    assert_eq!(both[1 - turned_away].wait()?.code(), Some(0));
    let shown = lab.invoke(&["show", "1"], 0)?;
    assert_eq!(shown["nodes"][0]["latest"]["attempt"], 2);
    assert_eq!(shown["nodes"][1]["latest"]["attempt"], 1);
    Ok(())
}

#[test]
fn only_the_run_whose_process_died_is_taken_for_cut_off() -> Result<()> {
    let lab = Lab::new(json!([slow_node()]))?;
    let mut first = lab.start_slow("1", "slow")?;
    let mut second = lab.start_slow("2", "slow")?;
    first.kill()?;
    first.wait()?;
    let cut_off = lab.invoke(&["show", "1"], 0)?;
    assert_eq!(cut_off["run"]["status"], "等待");
    assert_eq!(cut_off["run"]["wait"], "中断");
    assert_eq!(lab.invoke(&["show", "2"], 0)?["run"]["status"], "运行中");
    write(&lab.path("release"), "")?;
    assert!(second.wait()?.success());
    Ok(())
}
