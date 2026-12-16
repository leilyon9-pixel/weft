//! A local, ordered release plan. Each release proves one behavior on the current checkout.
//! Only the engine writes the plan. Agents receive the goal and published module notes.
use crate::{
    project::{Project, command, git},
    runner,
};
use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

#[cfg(test)]
mod tests;

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    pub versions: Vec<Version>,
}

/// Read-only index of actual issues. A version can pass without ever creating one.
#[derive(Default)]
pub struct IssueBoards {
    owners: HashMap<i64, i64>,
    modules: HashMap<i64, Vec<IssueGroup>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IssueGroup {
    pub state: State,
    pub issues: Vec<IssueCard>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IssueCard {
    pub id: i64,
    pub version: usize,
    pub title: String,
}

impl IssueBoards {
    pub fn owner(&self, issue: i64) -> Option<i64> {
        self.owners.get(&issue).copied()
    }

    pub fn groups(&self, module: i64) -> &[IssueGroup] {
        self.modules.get(&module).map_or(&[], Vec::as_slice)
    }

    pub fn progress(&self, module: i64) -> (usize, usize) {
        let mut delivered = 0;
        let mut total = 0;
        for group in self.groups(module) {
            total += group.issues.len();
            if group.state == State::Delivered {
                delivered += group.issues.len();
            }
        }
        (delivered, total)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Spec {
    pub module: String,
    pub goal: String,
    pub test: String,
    #[serde(default)]
    pub review: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Version {
    pub id: usize,
    pub node: i64,
    pub spec: Spec,
    pub state: State,
    pub issue: Option<i64>,
    pub history: Vec<Record>,
    pub note: String,
    pub evidence: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub event: String,
    pub body: String,
}
#[derive(Debug, Copy, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum State {
    Planned,
    Checking,
    Blocked,
    NeedsChange,
    Working,
    Interrupted,
    Reviewing,
    Delivered,
}
impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Planned => "计划中",
            Self::Checking => "验收中",
            Self::Blocked => "未能验证",
            Self::NeedsChange => "待修改",
            Self::Working => "执行中",
            Self::Interrupted => "需核对",
            Self::Reviewing => "待体验",
            Self::Delivered => "已交付",
        }
    }
}
impl Version {
    fn record(&mut self, event: &str, body: impl Into<String>) {
        self.history.push(Record {
            event: event.into(),
            body: body.into(),
        });
    }
}

pub enum Action {
    Add(Spec),
    Check,
    Pi(usize),
    Patch(usize, PathBuf),
    Confirm(usize),
    Correct(usize, String),
    Defer(usize, String),
}
impl Plan {
    pub fn issue_boards(&self) -> IssueBoards {
        let mut boards = IssueBoards::default();
        for v in &self.versions {
            let Some(id) = v.issue else { continue };
            boards.owners.insert(id, v.node);
            let groups = boards.modules.entry(v.node).or_default();
            let index = groups
                .iter()
                .position(|g| g.state == v.state)
                .unwrap_or_else(|| {
                    groups.push(IssueGroup {
                        state: v.state,
                        issues: Vec::new(),
                    });
                    groups.len() - 1
                });
            groups[index].issues.push(IssueCard {
                id,
                version: v.id,
                title: v.spec.goal.clone(),
            });
        }
        // Keep the plan's order within a state, with finished work at the bottom.
        for groups in boards.modules.values_mut() {
            groups.sort_by_key(|g| match g.state {
                State::NeedsChange => 0,
                State::Interrupted => 1,
                State::Blocked => 2,
                State::Planned => 3,
                State::Working => 4,
                State::Checking => 5,
                State::Reviewing => 6,
                State::Delivered => 7,
            });
        }
        boards
    }

    pub fn load(p: &Project) -> Result<Self> {
        let body: Option<String> =
            p.db.query_row("SELECT body FROM release_plan WHERE id=1", [], |r| r.get(0))
                .optional()?;
        Ok(match body {
            Some(s) => serde_json::from_str(&s)?,
            None => Self::default(),
        })
    }
    fn save(&self, db: &Connection) -> Result<()> {
        db.execute("INSERT INTO release_plan(id,body) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body",
            [serde_json::to_string(self)?])?;
        Ok(())
    }
    pub fn current(&self) -> Option<&Version> {
        self.versions.iter().find(|v| v.state != State::Delivered)
    }
    pub fn progress(&self) -> String {
        let delivered = self
            .versions
            .iter()
            .filter(|v| v.state == State::Delivered)
            .count();
        format!("已交付 {delivered} / {}", self.versions.len())
    }
    pub fn summary(&self) -> String {
        let mut s = self.progress();
        for v in &self.versions {
            s.push_str(&format!(
                "\nV{}  {}  {} · {}  {}",
                v.id,
                v.state.label(),
                v.spec.module,
                v.spec.goal,
                v.issue.map(|id| format!("Issue #{id}")).unwrap_or_default()
            ));
        }
        s
    }
    fn add(&mut self, p: &Project, mut spec: Spec) -> Result<()> {
        spec.module = spec.module.trim().to_string();
        spec.goal = spec.goal.trim().to_string();
        spec.test = spec.test.trim().to_string();
        ensure!(
            !spec.module.is_empty() && !spec.goal.is_empty(),
            "请填写节点与需求"
        );
        valid_test(&spec.test)?;
        let head = git(&p.root, &["rev-parse", "HEAD"])?;
        let tx = rusqlite::Transaction::new_unchecked(&p.db, TransactionBehavior::Immediate)?;
        let ids: Vec<i64> = tx
            .prepare("SELECT id FROM nodes WHERE kind='Module' AND title=?")?
            .query_map([&spec.module], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let node = match ids.as_slice() {
            [one] => *one,
            [] => Project::insert(&tx, None, "Module", &spec.module, &head, "", "")?,
            _ => bail!("多个节点同名，请使用唯一的模块名称"),
        };
        let id = self.versions.len() + 1;
        self.versions.push(Version {
            id,
            node,
            spec,
            state: State::Planned,
            issue: None,
            history: vec![],
            note: String::new(),
            evidence: String::new(),
        });
        self.save(&tx)?;
        tx.commit()?;
        Ok(())
    }
    fn prompt(&self, p: &Project, v: &Version) -> Result<String> {
        let rule: String =
            p.db.query_row("SELECT decision FROM nodes WHERE id=?", [v.node], |r| {
                r.get(0)
            })?;
        let notes = self
            .versions
            .iter()
            .filter(|a| a.node == v.node && a.state == State::Delivered)
            .rev()
            .take(6)
            .map(|a| format!("V{} {} {}", a.id, a.spec.goal, a.note))
            .collect::<Vec<_>>()
            .join("\n");
        let failure = v
            .history
            .iter()
            .rev()
            .find(|a| a.event == "未通过")
            .map(|a| a.body.as_str())
            .unwrap_or("");
        Ok(format!(
            "你负责节点「{}」的 Issue #{}，只处理本次需求：{}\n节点规则：{}\n已交付的节点记录：{}\n验收测试：{}\n失败证据：{}\n在当前工作目录完成最小代码改动，保留其他未提交修改。不得更改或跳过验收测试，不改 .git、Discuss，不提交、不推送、不启动 PiNode。返回改动摘要和交接注意事项。由引擎独立执行验收。",
            v.spec.module,
            v.issue.context("缺少 Issue")?,
            v.spec.goal,
            rule,
            notes,
            v.spec.test,
            failure
        ))
    }
}
fn valid_test(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | ':')),
        "请填完整的 Rust 单元测试名，例如 cycle::tests::progress"
    );
    Ok(())
}

// Fingerprint the actual Rust workspace, including uncommitted and new source files.
// This is a local evidence identifier, not a Git commit or a cross-build cache.
fn fingerprint(root: &Path) -> Result<String> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::io::Read;
    let mut hash = DefaultHasher::new();
    let list = command("git")
        .current_dir(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()?;
    ensure!(list.status.success(), "无法读取工作目录");
    let mut buffer = vec![0; 64 * 1024];
    for name in list.stdout.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let name = std::str::from_utf8(name)?;
        if name.starts_with("Discuss/") || name.starts_with("target/") {
            continue;
        }
        let path = root.join(name);
        name.hash(&mut hash);
        let exists = path.is_file();
        exists.hash(&mut hash);
        if exists {
            let mut file = fs::File::open(path)?;
            file.metadata()?.len().hash(&mut hash);
            loop {
                let n = file.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                hash.write(&buffer[..n]);
            }
        }
    }
    Ok(format!("{:016x}", hash.finish()))
}

enum Verdict {
    Pass,
    Fail,
    Blocked,
}
fn classify(ok: bool, log: &str, test: &str) -> Verdict {
    let count = |mark: &str| {
        log.lines()
            .filter(|s| *s == format!("test {test} ... {mark}"))
            .count()
    };
    let passed = count("ok");
    let failed = count("FAILED");
    if passed + failed + count("ignored") != 1 {
        Verdict::Blocked
    } else if ok && passed == 1 {
        Verdict::Pass
    } else if !ok && failed == 1 {
        Verdict::Fail
    } else {
        Verdict::Blocked
    }
}

pub type Stop = Arc<AtomicBool>;
pub fn dispatch(
    p: &Project,
    action: Action,
    stop: Stop,
    events: &mpsc::Sender<String>,
) -> Result<Plan> {
    let storage = Path::new(p.db.path().context("需要本地工程数据库")?)
        .parent()
        .context("工程目录无效")?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(storage.join("release.lock"))?;
    FileExt::try_lock_exclusive(&lock).context("此工程正在推进版本，请稍后重试")?;
    let mut plan = Plan::load(p)?;
    if let Some(v) = plan
        .versions
        .iter_mut()
        .find(|v| matches!(v.state, State::Working | State::Checking))
    {
        v.state = State::Interrupted;
        v.record(
            "中断",
            "上次执行没有返回结果。先复验工作区，不自动重复修改。",
        );
        plan.save(&p.db)?;
    }
    let current = || plan.current().map(|v| v.id);
    match action {
        Action::Add(s) => {
            plan.add(p, s)?;
            return Ok(plan);
        }
        Action::Defer(id, reason) => {
            ensure!(
                current() == Some(id) && !reason.trim().is_empty(),
                "只能调整当前版本，需注明原因"
            );
            let idx = plan.versions.iter().position(|v| v.id == id).unwrap();
            ensure!(
                idx + 1 < plan.versions.len()
                    && !matches!(
                        plan.versions[idx].state,
                        State::Reviewing | State::Interrupted
                    ),
                "当前版本不可后移"
            );
            let mut v = plan.versions.remove(idx);
            v.record("后移", reason);
            plan.versions.push(v);
            plan.save(&p.db)?;
            return Ok(plan);
        }
        Action::Correct(id, test) => {
            valid_test(&test)?;
            ensure!(current() == Some(id), "当前版本已改变");
            let v = plan.versions.iter_mut().find(|v| v.id == id).unwrap();
            ensure!(
                v.issue.is_none() && matches!(v.state, State::Planned | State::Blocked),
                "只可更正尚未建单的无效测试名"
            );
            v.record("更正验收入口", format!("{} → {test}", v.spec.test));
            v.spec.test = test;
            v.state = State::Planned;
            plan.save(&p.db)?;
            return Ok(plan);
        }
        Action::Confirm(id) => {
            ensure!(current() == Some(id), "当前版本已改变");
            let v = plan.versions.iter_mut().find(|v| v.id == id).unwrap();
            ensure!(v.state == State::Reviewing, "当前版本还未进入体验阶段");
            ensure!(
                fingerprint(&p.root)? == v.evidence,
                "工作区已改变，请重新验收后再确认"
            );
            v.record("体验确认", "已确认当前验收版本");
            v.state = State::Delivered;
            let tx = p.db.unchecked_transaction()?;
            if let Some(id) = v.issue {
                tx.execute(
                    "UPDATE nodes SET status=?1 WHERE id=?2 AND kind='Task'",
                    rusqlite::params![v.state.label(), id],
                )?;
            }
            plan.save(&tx)?;
            tx.commit()?;
        }
        Action::Pi(id) | Action::Patch(id, _) => {
            ensure!(current() == Some(id), "当前版本已改变，请刷新");
            let idx = plan.versions.iter().position(|v| v.id == id).unwrap();
            let v = &plan.versions[idx];
            ensure!(
                v.state == State::NeedsChange && v.issue.is_some(),
                "先执行检查，只有目标测试失败才允许修改"
            );
            ensure!(
                fingerprint(&p.root)? == v.evidence,
                "工作区有新改动，请先复验"
            );
            let prompt = plan.prompt(p, v)?;
            let v = &mut plan.versions[idx];
            v.state = State::Working;
            v.record(
                "启动",
                if matches!(action, Action::Pi(_)) {
                    "Pi · 本地会话"
                } else {
                    "本地补丁"
                },
            );
            plan.save(&p.db)?;
            let outcome = match action {
                Action::Patch(_, path) => apply_patch(&p.root, &path),
                _ => runner::execute(
                    runner::Route::PiChatGpt,
                    &p.root,
                    &prompt,
                    runner::GPT_MODEL,
                    stop.clone(),
                    events,
                    &mpsc::channel().0,
                ),
            };
            let v = &mut plan.versions[idx];
            match outcome {
                Ok(note) => {
                    v.note = note.clone();
                    v.record("执行摘要", note);
                }
                Err(e) => {
                    v.state = State::Interrupted;
                    v.record("执行未完成", format!("{e:#}"));
                    plan.save(&p.db)?;
                    return Err(e);
                }
            }
            plan.save(&p.db)?;
        }
        Action::Check => {}
    }
    for idx in 0..plan.versions.len() {
        let v = &mut plan.versions[idx];
        if v.state == State::Delivered {
            continue;
        }
        let _ = events.send(format!("V{} · 验收 {}", v.id, v.spec.test));
        v.state = State::Checking;
        let test = v.spec.test.clone();
        plan.save(&p.db)?;
        let result = verify(&p.root, &test, stop.clone());
        let v = &mut plan.versions[idx];
        let (verdict, log, stamp) =
            result.unwrap_or_else(|e| (Verdict::Blocked, format!("{e:#}"), String::new()));
        v.evidence = stamp;
        let tx = rusqlite::Transaction::new_unchecked(&p.db, TransactionBehavior::Immediate)?;
        match verdict {
            Verdict::Pass => {
                v.record("通过", log);
                v.state = if v.spec.review {
                    State::Reviewing
                } else {
                    State::Delivered
                };
                if v.note.is_empty() {
                    v.note = if v.issue.is_some() {
                        "工作区修订通过验收"
                    } else {
                        "已有能力满足目标，无需建单"
                    }
                    .into()
                }
            }
            Verdict::Fail => {
                if v.issue.is_none() {
                    let head = git(&p.root, &["rev-parse", "HEAD"])?;
                    v.issue = Some(Project::insert(
                        &tx,
                        Some(v.node),
                        "Task",
                        &v.spec.goal,
                        &head,
                        "",
                        "",
                    )?);
                }
                v.record("未通过", log);
                v.state = State::NeedsChange;
            }
            Verdict::Blocked => {
                v.record("未能验证", log);
                v.state = State::Blocked;
            }
        }
        if let Some(issue) = v.issue {
            tx.execute(
                "UPDATE nodes SET status=?1,reply=?2 WHERE id=?3 AND kind='Task'",
                rusqlite::params![v.state.label(), v.note, issue],
            )?;
        }
        let done = v.state == State::Delivered;
        plan.save(&tx)?;
        tx.commit()?;
        if !done || stop.load(Ordering::Relaxed) {
            break;
        }
    }
    Ok(plan)
}
fn verify(root: &Path, test: &str, stop: Stop) -> Result<(Verdict, String, String)> {
    let stamp = fingerprint(root)?;
    let (ok, log) = runner::cargo_tests(
        root,
        &[
            "--release",
            "--offline",
            "--locked",
            "--lib",
            "--bins",
            "--",
            test,
            "--exact",
            "--color",
            "never",
        ],
        stop,
    )?;
    ensure!(stamp == fingerprint(root)?, "验收过程中工作区改变，请复验");
    let verdict = classify(ok, &log, test);
    let prefix = if matches!(verdict, Verdict::Blocked) {
        "未取得唯一测试结果。请核对完整测试名、编译或环境。\n"
    } else {
        ""
    };
    Ok((verdict, format!("{prefix}{test} · {stamp}\n{log}"), stamp))
}
fn apply_patch(root: &Path, path: &Path) -> Result<String> {
    let patch = std::path::absolute(path)?;
    let run = |flag: &str| -> Result<String> {
        let out = command("git")
            .current_dir(root)
            .args(["apply", flag, "--"])
            .arg(&patch)
            .output()?;
        ensure!(
            out.status.success(),
            "补丁未应用：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    };
    let stat = run("--stat")?;
    run("--apply")?;
    Ok(stat)
}
