use anyhow::{Context, Result, ensure};
use pinode::project::{self, Project};
use serde_json::Value;
use std::{fs, path::Path, process::Command};
use tempfile::TempDir;

struct Fixture {
    repo: TempDir,
    profile: TempDir,
    project: Project,
}

#[test]
fn preview_is_read_only_and_first_open_initializes_once() -> Result<()> {
    let fixture = Fixture::new(false)?;
    let root = fixture.repo.path();
    fs::write(
        root.join("design.md"),
        "| 模块 | 文件 | 用途 |\n| --- | --- | --- |\n| 登录 | `login.ts` | 校验账号 |\n",
    )?;
    fs::write(root.join("login.ts"), "import { read } from './store';")?;
    fs::write(root.join("store.ts"), "export const read = () => 1;")?;
    let preview = fixture.invoke(&["init", "--preview"], true)?;
    assert_eq!(preview["graph"]["sources"], 2);
    assert!(fixture.project.nodes()?.is_empty());
    assert_eq!(
        fixture.invoke(&["graph"], true)?["nodes"],
        serde_json::json!([])
    );
    let first = fixture.invoke(&["open"], true)?;
    assert_eq!(first["added"]["modules"], 2);
    assert_eq!(first["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(first["links"].as_array().unwrap().len(), 1);
    assert!(
        first["sources"]
            .as_object()
            .unwrap()
            .values()
            .any(|m| m["title"] == "登录"
                && m["summary"] == "校验账号"
                && m["document"] == "design.md:3")
    );
    fs::write(root.join("extra.ts"), "export const x = 1;")?;
    let reopened = fixture.invoke(&["open"], true)?;
    assert_eq!(reopened["added"]["modules"], 0);
    assert_eq!(first["nodes"], reopened["nodes"]);
    assert_eq!(
        first["sources"],
        fixture.invoke(&["graph"], true)?["sources"]
    );
    let scan = fixture.invoke(&["init"], true)?;
    assert_eq!(scan["added"]["modules"], 1);
    assert_eq!(scan["added"]["links"], 0);
    Ok(())
}

#[test]
fn agents_edit_module_layout_and_links_without_a_window() -> Result<()> {
    let f = Fixture::new(false)?;
    let a = id(&f.invoke(&["module", "商店"], true)?)?;
    let b = id(&f.invoke(&["module", "背包"], true)?)?;
    let child = id(&f.invoke(&["task", &a, "结算"], true)?)?;
    assert_eq!(
        f.invoke(&["board", &a], true)?["groups"],
        serde_json::json!([])
    );
    assert!(f.invoke(&["board", &child], false)?["error"].is_string());
    assert_eq!(f.invoke(&["link", &a, &b], true)?["changed"], true);
    assert_eq!(f.invoke(&["link", &a, &b], true)?["changed"], false);
    assert_eq!(
        f.invoke(&["graph"], true)?["links"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    f.invoke(&["move", &a, "-40.5", "230"], true)?;
    assert_eq!(f.invoke(&["show", &a], true)?["x"], -40.5);
    for args in [
        vec!["link", &a, &a],
        vec!["link", &a, &child],
        vec!["move", &child, "3", "4"],
        vec!["move", &b, "NaN", "4"],
    ] {
        assert!(f.invoke(&args, false)?["error"].is_string());
    }
    assert_eq!(f.invoke(&["unlink", &a, &b], true)?["changed"], true);
    assert_eq!(f.invoke(&["unlink", &a, &b], true)?["changed"], false);
    assert_eq!(f.invoke(&["graph"], true)?["links"], serde_json::json!([]));
    Ok(())
}

impl Fixture {
    fn new(rust: bool) -> Result<Self> {
        let repo = tempfile::tempdir()?;
        project::git(repo.path(), &["init"])?;
        if rust {
            fs::create_dir(repo.path().join("src"))?;
            fs::write(repo.path().join(".gitignore"), "/target/\n")?;
            fs::write(
                repo.path().join("Cargo.toml"),
                "[package]\nname='pinode-cli-fixture'\nversion='0.0.0'\nedition='2021'\n",
            )?;
            fs::write(
                repo.path().join("src/lib.rs"),
                "#[test] fn fixture_passes() { assert_eq!(2 + 2, 4); }\n",
            )?;
        }
        project::snapshot(repo.path())?;
        // Keep a desktop-style project open throughout the CLI calls.
        let project = Project::open(repo.path())?;
        Ok(Self {
            repo,
            project,
            profile: tempfile::tempdir()?,
        })
    }

    fn invoke(&self, args: &[&str], success: bool) -> Result<Value> {
        let output = Command::new(env!("CARGO_BIN_EXE_pinode-cli"))
            .arg("--project")
            .arg(self.repo.path())
            .arg("--json")
            .args(args)
            .env("PI_CODING_AGENT_DIR", self.profile.path())
            .output()?;
        ensure!(
            output.status.success() == success,
            "{args:?} → {}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout)
            .with_context(|| format!("解析 {args:?} 的 JSON 输出"))
    }

    fn task(&self) -> Result<String> {
        let module = self.invoke(&["module", "测试模块"], true)?;
        let task = self.invoke(&["task", &id(&module)?, "对照任务"], true)?;
        assert_eq!(task["parent"], module["id"]);
        id(&task)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(nodes) = self.project.nodes() {
            for node in nodes {
                let dir = self.project.runs.join(node.id.to_string());
                if dir.is_dir() {
                    let _ = project::git(
                        self.repo.path(),
                        &["worktree", "remove", "--force", dir.to_str().unwrap()],
                    );
                }
            }
        }
        let _ = fs::remove_dir(&self.project.runs);
    }
}

fn id(node: &Value) -> Result<String> {
    Ok(node["id"].as_i64().context("输出缺少节点编号")?.to_string())
}

#[test]
fn cli_creates_turns_and_reads_shared_graph_context_and_revisions() -> Result<()> {
    let fixture = Fixture::new(true)?;
    let task = fixture.task()?;
    let first = fixture.invoke(&["test", &task], true)?;
    let first_id = id(&first)?;
    assert_eq!(first["status"], "已完成");
    assert!(first["reply"].as_str().unwrap().contains("fixture_passes"));
    assert!(first["events"].as_array().unwrap().len() >= 2);

    let adopted = fixture.invoke(&["adopt", &first_id, "task", "只在该任务复用结论"], true)?;
    assert_eq!(adopted["decision_scope"], "task");
    let second = fixture.invoke(&["test", &first_id], true)?;
    let second_id = id(&second)?;
    assert_eq!(second["base"], first["snapshot"]);
    assert_eq!(
        fixture.invoke(&["show", &second_id], true)?["snapshot"],
        second["snapshot"]
    );
    let context = fixture.invoke(&["context", &second_id], true)?;
    assert!(
        context["input"]
            .as_str()
            .unwrap()
            .contains("只在该任务复用结论")
    );
    assert!(
        context["sources"].as_array().unwrap().iter().any(|source| {
            source["kind"] == "task_decision" && source["node_id"] == first["id"]
        })
    );
    assert_eq!(
        fixture.invoke(&["diff", &first_id, &second_id], true)?["diff"],
        ""
    );
    let graph = fixture.invoke(&["graph"], true)?;
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["id"] == second["id"])
    );
    assert!(
        fixture
            .project
            .nodes()?
            .iter()
            .any(|node| node.id.to_string() == second_id)
    );
    Ok(())
}

#[test]
fn cli_persists_failed_work_and_missing_login_without_network_access() -> Result<()> {
    let fixture = Fixture::new(false)?;
    let task = fixture.task()?;
    let failed_test = fixture.invoke(&["test", &task], false)?;
    assert_eq!(failed_test["status"], "失败");
    assert!(
        failed_test["reply"]
            .as_str()
            .unwrap()
            .contains("Cargo.toml")
    );
    assert!(
        failed_test["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e == "结束 · 失败")
    );
    assert_eq!(
        fixture.invoke(&["status"], true)?["status"],
        "login_required"
    );
    let failed_run = fixture.invoke(&["run", &task, "本轮不会联系订阅服务"], false)?;
    assert_eq!(failed_run["status"], "失败");
    assert!(
        failed_run["reply"]
            .as_str()
            .unwrap()
            .contains("pinode-cli login")
    );
    let failed_id = id(&failed_run)?;
    assert_eq!(
        fixture.invoke(&["show", &failed_id], true)?["status"],
        "失败"
    );
    assert!(!Path::new(failed_run["worktree"].as_str().unwrap()).exists());
    assert!(fixture.invoke(&["run", &task], false)?["error"].is_string());
    Ok(())
}
