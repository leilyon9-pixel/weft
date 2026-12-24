//! A step that is cut off leaves what it had finished to the execution that
//! takes it up.

use super::*;

fn text(path: &Path) -> Result<String> {
    fs::read_to_string(path).with_context(|| path.display().to_string())
}

#[test]
fn a_killed_command_goes_on_from_the_items_it_had_finished() -> Result<()> {
    let lab = Lab::new(json!([
        {"id":"sweep","title":"逐项测","kind":"command","run":["sweep"]},
    ]))?;
    // Two items, each noted in the lab when it is really done. The second
    // waits until the lab lets it go.
    write(
        &lab.path("sweep.mjs"),
        r#"
        import { appendFileSync, existsSync, writeFileSync } from "node:fs";
        const lab = new URL(".", import.meta.url), dir = process.env.WEFT_PARTIAL_DIR;
        for (const item of ["one", "two"]) {
            if (existsSync(`${dir}/${item}.txt`)) continue;
            if (item === "two" && !existsSync(new URL("release", lab))) {
                writeFileSync("../started", "");
                setTimeout(() => process.exit(1), 45000);
                await new Promise(() => {});
            }
            appendFileSync(new URL("done.txt", lab), item + "\n");
            writeFileSync(`${dir}/${item}.txt`, item);
        }
    "#,
    )?;
    lab.redefine(|w| w["commands"]["sweep"] = json!(["node", "../../../../sweep.mjs"]))?;
    let mut child = lab.start_slow("1", "sweep")?;
    child.kill()?;
    child.wait()?;
    assert_eq!(lab.invoke(&["show", "1"], 0)?["run"]["wait"], "中断");
    assert_eq!(text(&lab.path("home/runs/1/steps/1/partial/one.txt"))?, "one");

    write(&lab.path("release"), "")?;
    lab.invoke(&["resume", "1"], 0)?;
    assert_eq!(text(&lab.path("done.txt"))?, "one\ntwo\n");

    // Doing the step over on purpose starts from nothing.
    lab.invoke(&["rerun", "1", "sweep"], 0)?;
    assert_eq!(text(&lab.path("done.txt"))?, "one\ntwo\none\ntwo\n");
    Ok(())
}

#[test]
fn an_agent_cut_off_twice_is_told_how_far_it_got() -> Result<()> {
    let lab = Lab::new(json!([{
        "id": "plan", "title": "方案", "kind": "agent",
        "reads": ["run.requirement"], "gives": {"plan": "方案"},
        "agent": {"executor": "claude", "model": "anthropic/claude-haiku-5-5", "effort": "low"}
    }]))?;
    let claude = lab.path("claude.mjs");
    write(
        &claude,
        r#"
        import { existsSync, readFileSync, writeFileSync } from "node:fs";
        const args = process.argv.slice(2), lab = new URL(".", import.meta.url);
        if (args[0] === "auth" && args[1] === "status") {
            console.log(JSON.stringify({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"}));
            process.exit(0);
        }
        const turn = [1, 2, 3].find(n => !existsSync(new URL(`prompt-${n}.txt`, lab)));
        const system = args[args.indexOf("--system-prompt") + 1];
        writeFileSync(new URL(`prompt-${turn}.txt`, lab), readFileSync(0, "utf8"));
        writeFileSync(new URL(`system-${turn}.txt`, lab), system);
        console.log(JSON.stringify({type:"system",subtype:"init",apiKeySource:"none"}));
        if (turn === 1) {
            console.log(JSON.stringify({type:"assistant",parent_tool_use_id:null,message:{content:[
                {type:"tool_use",id:"w1",name:"TodoWrite",input:{todos:[
                    {content:"读现状",status:"completed"},
                    {content:"写方案",status:"in_progress"},
                    {content:"列风险",status:"pending"}]}}]}}));
            writeFileSync(process.env.WEFT_PARTIAL_DIR + "/现状.md", "已读完");
        }
        if (turn < 3) {
            console.error("connection lost");
            process.exit(1);
        }
        console.log(JSON.stringify({type:"result",is_error:false,structured_output:{plan:"好"}}));
    "#,
    )?;
    let go = |args: &[&str], code: i32| -> Result<()> {
        let out = lab.command(args).env("WEFT_CLAUDE", &claude).output()?;
        ensure!(
            out.status.code() == Some(code),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    go(&START, 3)?;
    go(&["resume", "1"], 3)?;
    go(&["resume", "1"], 0)?;

    let first = lab.path("home").join("runs/1/steps/1/partial");
    let same = |system: &str| system.replace('\\', "/").contains(&*first.to_string_lossy().replace('\\', "/"));
    assert!(!text(&lab.path("prompt-1.txt"))?.contains("没有做完"));
    assert!(same(&text(&lab.path("system-1.txt"))?));
    // The second execution made no list and kept nothing of its own, so the
    // third is told what the first one left.
    for turn in [2, 3] {
        let prompt = text(&lab.path(&format!("prompt-{turn}.txt")))?;
        for said in ["没有做完", "[已完成] 读现状", "[进行中] 写方案", "[未开始] 列风险", "- 现状.md"] {
            assert!(prompt.contains(said), "{turn} {said}: {prompt}");
        }
        assert!(same(&text(&lab.path(&format!("system-{turn}.txt")))?));
    }
    Ok(())
}
