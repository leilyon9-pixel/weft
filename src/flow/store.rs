use anyhow::{Context, Result, anyhow};
use fs2::FileExt;
use rusqlite::{
    Connection, OptionalExtension, Row, ToSql, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// An enum stored and shown as fixed text.
macro_rules! text_enum {
    ($name:ident { $($variant:ident = $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
        pub enum $name { $(#[serde(rename=$text)] $variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(self.as_str().into())
            }
        }
        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    other => Err(FromSqlError::Other(format!("未知的值 {other}").into())),
                }
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }
    };
}
text_enum!(RunStatus {
    Running = "运行中",
    Waiting = "等待",
    Done = "完成",
    Stopped = "已停止",
});
text_enum!(Wait {
    Confirm = "确认",
    Failed = "不通过",
    Exhausted = "回边用完",
    Interrupted = "中断",
    ExtraUsage = "额外用量",
});
text_enum!(StepStatus {
    Running = "运行中",
    Waiting = "等待",
    Passed = "通过",
    Failed = "不通过",
    Interrupted = "中断",
});
text_enum!(Trigger {
    Forward = "前进",
    Back = "回边",
    Retry = "重试",
    Rerun = "重跑",
});

#[derive(Serialize)]
pub struct Run {
    pub id: i64,
    pub name: String,
    pub workflow: String,
    pub product: String,
    /// First line of the requirement, enough to recognise the run.
    pub requirement: String,
    pub base: String,
    pub branch: String,
    pub status: RunStatus,
    pub wait: Option<Wait>,
    pub allow_extra_usage: bool,
    pub elapsed_seconds: u64,
    pub created: String,
    pub updated: String,
}

#[derive(Serialize)]
pub struct Step {
    pub superseded: bool,
    pub id: i64,
    pub node: String,
    pub attempt: i64,
    pub trigger: Trigger,
    /// The failed step that sent the run back here.
    pub cause: Option<i64>,
    pub status: StepStatus,
    /// Code before and after. `after` stays empty if the process died.
    #[serde(skip)]
    pub before: String,
    #[serde(skip)]
    pub after: String,
    /// Times the user allowed going back beyond the limit, granted here.
    pub more: u64,
    pub reason: String,
    pub activity: String,
    pub denied: Value,
    pub usage: Value,
    pub started: String,
    pub finished: Option<String>,
}

#[derive(Serialize)]
pub struct Output {
    pub name: String,
    pub path: PathBuf,
    #[serde(skip)]
    pub fingerprint: String,
}

#[derive(Serialize)]
pub struct Input {
    pub name: String,
    /// The step that produced it. The requirement comes from no step.
    pub from_step: Option<i64>,
    pub path: PathBuf,
    /// Sent along by the node that failed, rather than read by this one.
    pub feedback: bool,
    #[serde(skip)]
    pub fingerprint: String,
}

pub struct NewStep<'a> {
    pub run: i64,
    pub node: &'a str,
    pub trigger: Trigger,
    pub cause: Option<i64>,
    pub status: StepStatus,
    pub definition: &'a str,
    pub before: &'a str,
}

pub struct Finish<'a> {
    pub status: StepStatus,
    pub reason: &'a str,
    pub after: &'a str,
    pub denied: Value,
    pub usage: Value,
}

#[derive(Serialize)]
pub struct StepEvent {
    pub id: i64,
    pub step: i64,
    pub seq: i64,
    pub kind: String,
    pub payload: Value,
    pub created: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "lowercase", deny_unknown_fields)]
pub enum Conversation {
    Architect {
        project: PathBuf,
        workflow: Option<PathBuf>,
    },
    Node {
        project: PathBuf,
        workflow: PathBuf,
        run_id: Option<i64>,
        node_id: String,
    },
}

text_enum!(Role { User="user", Assistant="assistant", System="system" });

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub proposal_json: Option<Value>,
}

#[derive(Serialize)]
pub struct SavedMessage {
    pub id: i64,
    #[serde(flatten)]
    pub message: Message,
    pub created: String,
}

struct ConversationKey<'a> {
    scope: &'static str,
    project: String,
    workflow: Option<String>,
    run_id: Option<i64>,
    node_id: Option<&'a str>,
}

impl Conversation {
    fn key(&self) -> Result<ConversationKey<'_>> {
        let absolute = |path: &PathBuf| -> Result<String> {
            anyhow::ensure!(!path.as_os_str().is_empty(), "对话路径不能为空");
            Ok(std::path::absolute(path)?
                .to_str()
                .context("对话路径编码错误")?
                .to_owned())
        };
        Ok(match self {
            Self::Architect { project, workflow } => ConversationKey {
                scope: "architect",
                project: absolute(project)?,
                workflow: workflow.as_ref().map(absolute).transpose()?,
                run_id: None,
                node_id: None,
            },
            Self::Node {
                project,
                workflow,
                run_id,
                node_id,
            } => {
                anyhow::ensure!(!node_id.trim().is_empty(), "缺少节点 ID");
                ConversationKey {
                    scope: "node",
                    project: absolute(project)?,
                    workflow: Some(absolute(workflow)?),
                    run_id: *run_id,
                    node_id: Some(node_id),
                }
            }
        })
    }
}

pub struct Store {
    db: Connection,
    file: PathBuf,
    lock: PathBuf,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS runs(
  id INTEGER PRIMARY KEY, name TEXT NOT NULL, workflow TEXT NOT NULL, product TEXT NOT NULL,
  requirement TEXT NOT NULL, base TEXT NOT NULL, branch TEXT NOT NULL,
  status TEXT NOT NULL, wait TEXT, stop INTEGER NOT NULL DEFAULT 0,
  allow_extra_usage INTEGER NOT NULL DEFAULT 0,
  created TEXT NOT NULL DEFAULT (datetime('now','localtime')),
  updated TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE TABLE IF NOT EXISTS steps(
  id INTEGER PRIMARY KEY, run INTEGER NOT NULL REFERENCES runs(id), node TEXT NOT NULL,
  attempt INTEGER NOT NULL, trigger TEXT NOT NULL, cause INTEGER REFERENCES steps(id),
  more INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL,
  definition TEXT NOT NULL, before TEXT NOT NULL, after TEXT NOT NULL DEFAULT '',
  activity TEXT NOT NULL DEFAULT '', reason TEXT NOT NULL DEFAULT '',
  denied TEXT NOT NULL DEFAULT '[]', usage TEXT NOT NULL DEFAULT '{}',
  started TEXT NOT NULL DEFAULT (datetime('now','localtime')), finished TEXT);
CREATE INDEX IF NOT EXISTS step_run ON steps(run);
CREATE TABLE IF NOT EXISTS outputs(
  step INTEGER NOT NULL REFERENCES steps(id), name TEXT NOT NULL, path TEXT NOT NULL,
  fingerprint TEXT NOT NULL, PRIMARY KEY(step,name));
CREATE TABLE IF NOT EXISTS inputs(
  step INTEGER NOT NULL REFERENCES steps(id), position INTEGER NOT NULL, name TEXT NOT NULL,
  from_step INTEGER REFERENCES steps(id), path TEXT NOT NULL, fingerprint TEXT NOT NULL,
  feedback INTEGER NOT NULL, PRIMARY KEY(step,position));
CREATE TABLE IF NOT EXISTS step_events(
  id INTEGER PRIMARY KEY, step INTEGER NOT NULL REFERENCES steps(id), seq INTEGER NOT NULL,
  kind TEXT NOT NULL, payload TEXT NOT NULL, created TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now','localtime')),
  UNIQUE(step,seq));
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL, project TEXT NOT NULL, workflow TEXT,
  run_id INTEGER REFERENCES runs(id), node_id TEXT, role TEXT NOT NULL, content TEXT NOT NULL,
  proposal_json TEXT, created TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE INDEX IF NOT EXISTS conversation ON messages(scope,project,workflow,run_id,node_id,id);
CREATE TABLE IF NOT EXISTS chat_proposals(message INTEGER PRIMARY KEY REFERENCES messages(id));
CREATE TABLE IF NOT EXISTS run_definitions(run INTEGER PRIMARY KEY REFERENCES runs(id),view_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS superseded(step INTEGER PRIMARY KEY REFERENCES steps(id));
";

impl Store {
    pub fn open(home: &Path) -> Result<Self> {
        fs::create_dir_all(home)?;
        let file = home.join("flow.sqlite");
        let db = Connection::open(&file)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
        db.execute_batch(SCHEMA)?;
        let store = Self {
            db,
            file,
            lock: home.join("flow.lock"),
        };
        store.recover()?;
        Ok(store)
    }

    /// Compare successive reads on the same connection, including its own writes.
    pub fn data_version(&self) -> Result<u64> {
        let version: u64 = self.db.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        Ok(version + self.db.total_changes())
    }

    pub fn event(&self, step: i64, kind: &str, payload: Value) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO step_events(step,seq,kind,payload)
            VALUES(?1,(SELECT coalesce(max(seq),0)+1 FROM step_events WHERE step=?1),?2,?3)",
            )?
            .execute(params![step, kind, payload.to_string()])?;
        Ok(())
    }

    pub fn events(&self, step: i64, after_seq: i64) -> Result<Vec<StepEvent>> {
        self.query(
            "SELECT * FROM step_events WHERE step=? AND seq>? ORDER BY seq",
            [step, after_seq],
            |r| {
                Ok(StepEvent {
                    id: r.get("id")?,
                    step: r.get("step")?,
                    seq: r.get("seq")?,
                    kind: r.get("kind")?,
                    payload: decode(r.get("payload")?)?,
                    created: r.get("created")?,
                })
            },
        )
    }

    pub fn append_message(&self, conversation: &Conversation, message: &Message) -> Result<i64> {
        let key = conversation.key()?;
        self.db.execute(
            "INSERT INTO messages(scope,project,workflow,run_id,node_id,role,content,proposal_json)
            VALUES(?,?,?,?,?,?,?,?)",
            params![
                key.scope,
                key.project,
                key.workflow,
                key.run_id,
                key.node_id,
                message.role,
                message.content,
                message.proposal_json.as_ref().map(Value::to_string)
            ],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn messages(&self, conversation: &Conversation) -> Result<Vec<SavedMessage>> {
        let key = conversation.key()?;
        self.query(
            "SELECT * FROM messages WHERE scope=? AND project=? AND workflow IS ?
             AND run_id IS ? AND node_id IS ? ORDER BY id",
            params![
                key.scope,
                key.project,
                key.workflow,
                key.run_id,
                key.node_id
            ],
            |r| {
                Ok(SavedMessage {
                    id: r.get("id")?,
                    created: r.get("created")?,
                    message: Message {
                        role: r.get("role")?,
                        content: r.get("content")?,
                        proposal_json: r
                            .get::<_, Option<String>>("proposal_json")?
                            .map(decode)
                            .transpose()?,
                    },
                })
            },
        )
    }

    pub fn save_turn(
        &self,
        scope: &Conversation,
        user: &str,
        assistant: &Message,
        previous: Option<i64>,
    ) -> Result<i64> {
        let tx = self.db.unchecked_transaction()?;
        self.append_message(
            scope,
            &Message {
                role: Role::User,
                content: user.into(),
                proposal_json: None,
            },
        )?;
        let rows = self.messages(scope)?;
        anyhow::ensure!(
            rows.iter().rev().nth(1).map(|m| m.id) == previous,
            "会话已更新，请重新发送"
        );
        if assistant.proposal_json.is_some() {
            for m in rows.iter().rev().filter(|m| {
                m.message
                    .proposal_json
                    .as_ref()
                    .is_some_and(|p| p["status"] == "pending")
            }) {
                self.resolve(m.id, "superseded")?;
            }
        }
        let id = self.append_message(scope, assistant)?;
        if assistant.proposal_json.is_some() {
            tx.execute("INSERT INTO chat_proposals(message) VALUES(?)", [id])?;
        }
        tx.commit()?;
        Ok(id)
    }

    /// Only validated assistant turns qualify. The generic history importer
    /// cannot create executable proposals.
    pub fn proposal(&self, id: i64) -> Result<(Conversation, Value)> {
        self.db
            .query_row(
                "SELECT m.* FROM messages m JOIN chat_proposals p ON p.message=m.id WHERE m.id=?",
                [id],
                |r| {
                    let project = PathBuf::from(r.get::<_, String>("project")?);
                    let workflow = r.get::<_, Option<String>>("workflow")?.map(PathBuf::from);
                    let scope = if r.get::<_, String>("scope")? == "architect" {
                        Conversation::Architect { project, workflow }
                    } else {
                        Conversation::Node {
                            project,
                            workflow: workflow.unwrap_or_default(),
                            run_id: r.get("run_id")?,
                            node_id: r.get("node_id")?,
                        }
                    };
                    Ok((scope, decode(r.get("proposal_json")?)?))
                },
            )
            .optional()?
            .context("找不到已验证的提案")
    }

    pub fn publish_proposal<T>(&self, id: i64, save: impl FnOnce() -> Result<T>) -> Result<T> {
        let tx = self.db.unchecked_transaction()?;
        self.resolve(id, "applied")?;
        let value = save()?;
        tx.commit()?;
        Ok(value)
    }

    pub fn resolve(&self, id: i64, status: &str) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE messages SET proposal_json=json_set(proposal_json,'$.status',?)
            WHERE id=? AND json_extract(proposal_json,'$.status')='pending'",
            params![status, id],
        )?;
        anyhow::ensure!(changed == 1, "提案已处理或已被替换");
        Ok(())
    }

    pub fn run_definition(&self, run: i64) -> Result<Option<super::WorkflowView>> {
        Ok(self
            .db
            .query_row(
                "SELECT view_json FROM run_definitions WHERE run=?",
                [run],
                |r| decode(r.get(0)?),
            )
            .optional()?)
    }

    fn lock_file(&self) -> Result<File> {
        Ok(File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.lock)?)
    }

    /// Held by the process that executes a run, for as long as it does.
    pub fn lock(&self) -> Result<File> {
        let file = self.lock_file()?;
        // Another command may hold it for a moment while it checks for
        // abandoned runs.
        let deadline = Instant::now() + Duration::from_secs(2);
        while FileExt::try_lock_exclusive(&file).is_err() {
            if Instant::now() > deadline {
                return Err(anyhow!("另一个运行正在执行，等它结束或先停止它"));
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(file)
    }

    /// A run marked as running while nobody holds the lock was cut off.
    pub(super) fn recover(&self) -> Result<()> {
        let file = self.lock_file()?;
        if FileExt::try_lock_exclusive(&file).is_err() {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        for step in self.query(
            "SELECT id FROM steps WHERE status=?",
            [StepStatus::Running],
            |r| r.get(0),
        )? {
            self.event(
                step,
                "step_end",
                json!({"status":StepStatus::Interrupted,"reason":"执行进程已退出"}),
            )?;
        }
        self.db.execute(
            "UPDATE steps SET status=?1, reason='执行进程已退出', finished=datetime('now','localtime')
             WHERE status=?2",
            params![StepStatus::Interrupted, StepStatus::Running],
        )?;
        self.db.execute(
            "UPDATE runs SET status=?1, wait=?2 WHERE status=?3",
            params![RunStatus::Waiting, Wait::Interrupted, RunStatus::Running],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn next_run_id(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("SELECT coalesce(max(id),0)+1 FROM runs", [], |r| r.get(0))?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add_run(
        &self,
        id: i64,
        name: &str,
        workflow: &Path,
        product: &Path,
        requirement: &str,
        base: &str,
        branch: &str,
    ) -> Result<()> {
        self.db.execute(
            "INSERT INTO runs(id,name,workflow,product,requirement,base,branch,status)
             VALUES(?,?,?,?,?,?,?,?)",
            params![
                id,
                name,
                workflow.to_string_lossy(),
                product.to_string_lossy(),
                requirement,
                base,
                branch,
                RunStatus::Running
            ],
        )?;
        Ok(())
    }

    pub fn set_run(&self, id: i64, status: RunStatus, wait: Option<Wait>) -> Result<()> {
        self.db.execute(
            "UPDATE runs SET status=?, wait=?, updated=datetime('now','localtime') WHERE id=?",
            params![status, wait, id],
        )?;
        Ok(())
    }

    /// Marks a run as being executed again and forgets any earlier stop.
    pub fn continue_run(&self, id: i64, allow_extra_usage: bool) -> Result<()> {
        self.db.execute(
            "UPDATE runs SET stop=0, allow_extra_usage=allow_extra_usage OR ? WHERE id=?",
            params![allow_extra_usage, id],
        )?;
        self.set_run(id, RunStatus::Running, None)
    }

    /// Retain history while retiring the old suffix of the execution.
    pub fn restart(
        &self,
        run: i64,
        from: i64,
        change: Option<(i64, &super::Workflow)>,
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO superseded(step) SELECT id FROM steps WHERE run=? AND id>=?",
            [run, from],
        )?;
        tx.execute(
            "UPDATE runs SET stop=0,allow_extra_usage=0 WHERE id=?",
            [run],
        )?;
        if let Some((proposal, workflow)) = change {
            self.resolve(proposal, "rerun")?;
            tx.execute(
                "INSERT OR REPLACE INTO run_definitions(run,view_json) VALUES(?,?)",
                params![run, serde_json::to_string(&workflow.view())?],
            )?;
        }
        self.set_run(run, RunStatus::Running, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Asks the process executing the run to stop.
    pub fn request_stop(&self, id: i64) -> Result<()> {
        self.db.execute("UPDATE runs SET stop=1 WHERE id=?", [id])?;
        Ok(())
    }

    /// Sets `cancel` once someone asks for the run to stop. Ends by itself
    /// when nothing else holds `cancel`.
    pub fn watch_stop(&self, id: i64, cancel: &Arc<AtomicBool>) -> Result<()> {
        let db = Connection::open(&self.file)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let cancel = Arc::downgrade(cancel);
        thread::spawn(move || {
            while let Some(cancel) = cancel.upgrade() {
                if db.query_row("SELECT stop FROM runs WHERE id=?", [id], |r| r.get(0)) == Ok(true)
                {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
                drop(cancel);
                thread::sleep(Duration::from_millis(300));
            }
        });
        Ok(())
    }

    /// Allows the failed step to send the run back `more` times beyond its
    /// limit.
    pub fn allow_more(&self, step: i64, more: u64) -> Result<()> {
        self.db.execute(
            "UPDATE steps SET more=more+? WHERE id=?",
            params![more, step],
        )?;
        Ok(())
    }

    const RUN_QUERY:&str="SELECT *, max(0, unixepoch(CASE WHEN status='运行中'
        THEN datetime('now','localtime') ELSE updated END) - unixepoch(created)) AS elapsed_seconds FROM runs";

    pub fn runs(&self) -> Result<Vec<Run>> {
        self.query(
            &format!("{} ORDER BY id DESC", Self::RUN_QUERY),
            [],
            run_row,
        )
    }

    pub fn run(&self, id: i64) -> Result<Run> {
        self.db
            .query_row(&format!("{} WHERE id=?", Self::RUN_QUERY), [id], run_row)
            .optional()?
            .with_context(|| format!("没有运行 #{id}"))
    }

    pub fn steps(&self, run: i64) -> Result<Vec<Step>> {
        self.query(
            "SELECT *, EXISTS(SELECT 1 FROM superseded WHERE step=steps.id) AS superseded FROM steps WHERE run=? ORDER BY id",
            [run],
            step_row,
        )
    }

    /// Records the start of a step together with what it read.
    pub fn add_step(&self, step: &NewStep, inputs: &[Input]) -> Result<i64> {
        let transaction = self.db.unchecked_transaction()?;
        transaction.execute(
            "INSERT INTO steps(run,node,attempt,trigger,cause,status,definition,before)
             VALUES(?1,?2,(SELECT count(*)+1 FROM steps WHERE run=?1 AND node=?2),?3,?4,?5,?6,?7)",
            params![
                step.run,
                step.node,
                step.trigger,
                step.cause,
                step.status,
                step.definition,
                step.before
            ],
        )?;
        let id = transaction.last_insert_rowid();
        for (position, input) in inputs.iter().enumerate() {
            transaction.execute(
                "INSERT INTO inputs(step,position,name,from_step,path,fingerprint,feedback)
                 VALUES(?,?,?,?,?,?,?)",
                params![
                    id,
                    position as i64,
                    input.name,
                    input.from_step,
                    input.path.to_string_lossy(),
                    input.fingerprint,
                    input.feedback
                ],
            )?;
        }
        self.event(
            id,
            "step_start",
            json!({"node": step.node,"trigger": step.trigger,"status":step.status}),
        )?;
        transaction.commit()?;
        Ok(id)
    }

    pub fn set_activity(&self, step: i64, text: &str) -> Result<()> {
        self.db.execute(
            "UPDATE steps SET activity=? WHERE id=?",
            params![text, step],
        )?;
        Ok(())
    }

    pub fn finish_step(&self, step: i64, finish: &Finish) -> Result<()> {
        let transaction = self.db.unchecked_transaction()?;
        transaction.execute(
            "UPDATE steps SET status=?, reason=?, after=?, denied=?, usage=?, activity='',
             finished=datetime('now','localtime') WHERE id=?",
            params![
                finish.status,
                finish.reason,
                finish.after,
                finish.denied.to_string(),
                finish.usage.to_string(),
                step
            ],
        )?;
        if finish.status == StepStatus::Interrupted {
            self.event(step, "error", json!({"message":finish.reason}))?;
        }
        self.event(
            step,
            "step_end",
            json!({"status":finish.status,"reason":finish.reason}),
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn add_output(&self, step: i64, name: &str, path: &Path, fingerprint: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO outputs(step,name,path,fingerprint) VALUES(?,?,?,?)",
            params![step, name, path.to_string_lossy(), fingerprint],
        )?;
        Ok(())
    }

    pub fn outputs(&self, step: i64) -> Result<Vec<Output>> {
        self.query(
            "SELECT * FROM outputs WHERE step=? ORDER BY name",
            [step],
            |r| {
                Ok(Output {
                    name: r.get("name")?,
                    path: PathBuf::from(r.get::<_, String>("path")?),
                    fingerprint: r.get("fingerprint")?,
                })
            },
        )
    }

    pub fn inputs(&self, step: i64) -> Result<Vec<Input>> {
        self.query(
            "SELECT * FROM inputs WHERE step=? ORDER BY position",
            [step],
            |r| {
                Ok(Input {
                    name: r.get("name")?,
                    from_step: r.get("from_step")?,
                    path: PathBuf::from(r.get::<_, String>("path")?),
                    feedback: r.get("feedback")?,
                    fingerprint: r.get("fingerprint")?,
                })
            },
        )
    }

    fn query<T>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        row: impl Fn(&Row) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.db.prepare(sql)?;
        let rows = statement.query_map(params, |r| row(r))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn decode<T: serde::de::DeserializeOwned>(text: String) -> rusqlite::Result<T> {
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn run_row(r: &Row) -> rusqlite::Result<Run> {
    Ok(Run {
        id: r.get("id")?,
        name: r.get("name")?,
        workflow: r.get("workflow")?,
        product: r.get("product")?,
        requirement: r.get("requirement")?,
        base: r.get("base")?,
        branch: r.get("branch")?,
        status: r.get("status")?,
        wait: r.get("wait")?,
        allow_extra_usage: r.get("allow_extra_usage")?,
        created: r.get("created")?,
        updated: r.get("updated")?,
        elapsed_seconds: r.get("elapsed_seconds")?,
    })
}

fn step_row(r: &Row) -> rusqlite::Result<Step> {
    let json = |name: &str| -> rusqlite::Result<Value> {
        Ok(serde_json::from_str(&r.get::<_, String>(name)?).unwrap_or_default())
    };
    Ok(Step {
        superseded: r.get("superseded")?,
        id: r.get("id")?,
        node: r.get("node")?,
        attempt: r.get("attempt")?,
        trigger: r.get("trigger")?,
        cause: r.get("cause")?,
        status: r.get("status")?,
        before: r.get("before")?,
        after: r.get("after")?,
        more: r.get("more")?,
        reason: r.get("reason")?,
        activity: r.get("activity")?,
        denied: json("denied")?,
        usage: json("usage")?,
        started: r.get("started")?,
        finished: r.get("finished")?,
    })
}
