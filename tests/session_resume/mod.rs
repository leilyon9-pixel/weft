//! A step that is cut off goes on in the conversation its CLI kept.

use super::*;

/// Stands in for both CLIs. Each call is noted as `{session, resumed, prompt}`,
/// where `session` is the one it runs in, and does what the lab's `next.txt`
/// says: `die`, `gone` or `deliver`.
const CLI: &str = r#"
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
const args = process.argv.slice(2), lab = new URL(".", import.meta.url);
const claude = import.meta.url.endsWith("claude.mjs");
const say = (event) => console.log(JSON.stringify(event));
if (args[1] === "status") {
    claude ? say({loggedIn: true, authMethod: "claude.ai", apiProvider: "firstParty"})
        : console.log("Logged in using ChatGPT");
    process.exit(0);
}
const calls = new URL("calls.txt", lab);
let made = 0;
try { made = readFileSync(calls, "utf8").trim().split("\n").length; } catch {}
const resumed = claude ? args[args.indexOf("--resume") + 1] : args.at(-2);
const resuming = args.includes(claude ? "--resume" : "resume");
const session = resuming ? resumed : `s-${made + 1}`;
appendFileSync(calls, JSON.stringify({session, resuming, prompt: readFileSync(0, "utf8")}) + "\n");
const next = readFileSync(new URL("next.txt", lab), "utf8");
if (next === "gone" && resuming) {
    if (claude) say({type: "result", is_error: true, errors: [`No conversation found with session ID: ${session}`]});
    else console.error(`Error: thread/resume failed: no rollout found for thread id ${session} (code -32600)`);
    process.exit(1);
}
say(claude ? {type: "system", subtype: "init", apiKeySource: "none", session_id: session}
    : {type: "thread.started", thread_id: session});
if (next === "die") {
    console.error("connection lost");
    process.exit(1);
}
if (claude) say({type: "result", is_error: false, structured_output: {plan: "好"}});
else writeFileSync(args[args.indexOf("-o") + 1], JSON.stringify({plan: "好"}));
"#;

struct Cut {
    lab: Lab,
}

impl Cut {
    fn new(executor: &str, model: &str) -> Result<Self> {
        let lab = Lab::new(json!([{
            "id": "plan", "title": "方案", "kind": "agent",
            "reads": ["run.requirement"], "gives": {"plan": "方案"},
            "agent": {"executor": executor, "model": model, "effort": "low"}
        }]))?;
        write(&lab.path("claude.mjs"), CLI)?;
        write(&lab.path("codex.mjs"), CLI)?;
        Ok(Self { lab })
    }

    fn go(&self, next: &str, args: &[&str], code: i32) -> Result<()> {
        write(&self.lab.path("next.txt"), next)?;
        let out = self
            .lab
            .command(args)
            .env("WEFT_CLAUDE", self.lab.path("claude.mjs"))
            .env("WEFT_CODEX", self.lab.path("codex.mjs"))
            .output()?;
        ensure!(
            out.status.code() == Some(code),
            "{args:?} → {}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    }

    /// The session of each call, whether it was resumed, and what it was told.
    fn calls(&self) -> Result<Vec<(String, bool, String)>> {
        fs::read_to_string(self.lab.path("calls.txt"))?
            .lines()
            .map(|line| {
                let call: Value = serde_json::from_str(line)?;
                Ok((
                    call["session"].as_str().context("session")?.to_owned(),
                    call["resuming"] == true,
                    call["prompt"].as_str().context("prompt")?.to_owned(),
                ))
            })
            .collect()
    }
}

#[test]
fn a_step_cut_off_twice_goes_on_in_one_conversation() -> Result<()> {
    for (executor, model) in [
        ("claude", "anthropic/claude-haiku-5-5"),
        ("codex", "openai-codex/gpt-6.2-sol"),
    ] {
        let cut = Cut::new(executor, model)?;
        cut.go("die", &START, 3)?;
        cut.go("die", &["resume", "1"], 3)?;
        cut.go("deliver", &["resume", "1"], 0)?;
        // Doing the step over on purpose starts another one.
        cut.go("deliver", &["rerun", "1", "plan"], 0)?;
        let calls = cut.calls()?;
        let sessions: Vec<_> = calls.iter().map(|c| (c.0.as_str(), c.1)).collect();
        assert_eq!(sessions, [("s-1", false), ("s-1", true), ("s-1", true), ("s-4", false)], "{executor}");
        for (_, resumed, prompt) in &calls {
            // The conversation already has the task; it is not told again.
            assert_eq!(prompt.contains("改成 hello"), !resumed, "{prompt}");
            assert_eq!(prompt.contains("从停下的地方接着做"), *resumed, "{prompt}");
        }
    }
    Ok(())
}

#[test]
fn a_lost_conversation_or_a_changed_task_starts_a_new_one() -> Result<()> {
    for (executor, model) in [
        ("claude", "anthropic/claude-haiku-5-5"),
        ("codex", "openai-codex/gpt-6.2-sol"),
    ] {
        let cut = Cut::new(executor, model)?;
        cut.go("die", &START, 3)?;
        cut.go("gone", &["resume", "1"], 0)?;
        let calls = cut.calls()?;
        assert_eq!((calls.len(), calls[1].1, calls[2].1), (3, true, false), "{executor}");
        assert!(calls[2].2.contains("改成 hello") && calls[2].2.contains("没有做完"));

        cut.go("die", &START, 3)?;
        write(&cut.lab.path("body.md"), "NEW_BODY")?;
        cut.lab.invoke(&["edit", "plan", "--run", "2", "--body", "body.md"], 0)?;
        cut.go("deliver", &["resume", "2"], 0)?;
        let calls = cut.calls()?;
        let last = calls.last().context("calls")?;
        assert!(!last.1 && last.2.contains("NEW_BODY"), "{executor}: {}", last.2);
    }
    Ok(())
}
