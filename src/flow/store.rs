use anyhow::{Context, Result, anyhow};
use fs2::FileExt;
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Row, ToSql, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
    Transaction, TransactionBehavior,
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
pub(super) use text_enum;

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
    Help = "求助",
});
text_enum!(Conclusion {
    Keep = "沿用",
    Revise = "改计划",
    Help = "求助",
    Rejected = "拒绝",
    Cut = "中断",
});
text_enum!(Outcome {
    Pending = "待验证",
    Passed = "通过",
    Failed = "仍不通过",
});
text_enum!(Author {
    Ai = "AI",
    User = "用户",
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

/// How a step that finished its run early put it, kept as its `run_end` event.
#[derive(Clone, Deserialize, Serialize)]
pub struct Ending {
    pub conclusion: String,
    pub reason: String,
}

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
    /// Set once the run is done because a step finished it early.
    pub ending: Option<Ending>,
    pub allow_extra_usage: bool,
    pub elapsed_seconds: u64,
    pub created: String,
    pub updated: String,
    /// The trigger that started it, unless someone did by hand.
    pub origin: Option<Origin>,
}

/// A trigger as it was when it started a run.
#[derive(Clone, Deserialize, Serialize)]
pub struct Origin {
    pub trigger: i64,
    pub kind: String,
    pub name: String,
}

/// One look at a run's plan: what was concluded and, if it changed the plan,
/// the version that came of it. Version 1 is the definition the run began with.
#[derive(Serialize)]
pub struct Revision {
    /// Only a conclusion that changed the plan takes a version number.
    pub version: Option<i64>,
    /// The version in effect when it was made.
    pub parent: i64,
    pub source: Author,
    /// The failed step that was reviewed, or the one a rerun replaced.
    pub step: Option<i64>,
    pub verdict: Conclusion,
    pub reason: String,
    /// The outputs it rests on, each with its name and path.
    pub evidence: Value,
    pub expected: String,
    pub changes: Value,
    pub diff: String,
    pub usage: Value,
    /// A rerun went back to before it.
    pub withdrawn: bool,
    pub created: String,
    /// Whether the step that led to this version passes now. Read from the
    /// steps, not stored.
    pub outcome: Option<Outcome>,
}

pub struct NewRevision<'a> {
    pub run: i64,
    pub source: Author,
    pub step: Option<i64>,
    pub verdict: Conclusion,
    pub reason: &'a str,
    pub evidence: Value,
    pub expected: &'a str,
    pub changes: Value,
    pub diff: &'a str,
    /// The new plan, if this changes it.
    pub plan: Option<&'a super::Workflow>,
    pub usage: Value,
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
    /// Set if this step finished the run.
    pub ending: Option<Ending>,
    pub activity: String,
    pub denied: Value,
    pub usage: Value,
    pub started: String,
    pub finished: Option<String>,
    /// The item of a list this step was done for, inside a loop.
    pub item: Option<Item>,
}

/// Where a loop over a list stands.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Item {
    /// The node that ends the loop.
    pub each: String,
    /// The newest step the loop depends on from outside. Items done since
    /// another one belong to an earlier pass.
    pub since: i64,
    /// Counted from 1.
    pub index: usize,
    pub total: usize,
    pub text: String,
}

impl Item {
    /// Such as `第 2/3 项`.
    pub fn place(&self) -> String {
        format!("第 {}/{} 项", self.index, self.total)
    }

    /// Such as `第 2/3 项 · 椅子`.
    pub fn label(&self) -> String {
        format!("{} · {}", self.place(), self.text)
    }
}

#[derive(Serialize)]
pub struct Output {
    pub name: String,
    pub path: PathBuf,
    pub fingerprint: String,
}

#[derive(Clone, Serialize)]
pub struct Input {
    pub name: String,
    /// The step that produced it. The requirement comes from no step.
    pub from_step: Option<i64>,
    pub path: PathBuf,
    /// Sent along by the node that failed, rather than read by this one.
    pub feedback: bool,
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
    pub item: Option<&'a Item>,
    /// The cut-off step this one takes up.
    pub continues: Option<i64>,
}

pub struct Finish<'a> {
    pub status: StepStatus,
    pub reason: &'a str,
    pub ending: Option<&'a Ending>,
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

fn lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?)
}

/// Locks `path` if nobody holds it.
pub(super) fn try_acquire(path: &Path) -> Result<Option<File>> {
    let file = lock_file(path)?;
    Ok(FileExt::try_lock_exclusive(&file).is_ok().then_some(file))
}

/// Locks `path`, waiting up to `wait` for whoever holds it.
pub(super) fn acquire(path: &Path, wait: Duration, busy: &str) -> Result<File> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(file) = try_acquire(path)? {
            return Ok(file);
        }
        if Instant::now() > deadline {
            return Err(anyhow!(busy.to_owned()));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// How long a write waits for another process's.
const BUSY_WAIT: Duration = Duration::from_secs(5);

pub struct Store {
    pub(super) db: Connection,
    file: PathBuf,
    pub(super) home: PathBuf,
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
CREATE TABLE IF NOT EXISTS revisions(
  id INTEGER PRIMARY KEY, run INTEGER NOT NULL REFERENCES runs(id), version INTEGER,
  parent INTEGER NOT NULL, source TEXT NOT NULL, step INTEGER REFERENCES steps(id),
  verdict TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '', evidence TEXT NOT NULL DEFAULT '[]',
  expected TEXT NOT NULL DEFAULT '', changes TEXT NOT NULL DEFAULT '[]',
  diff TEXT NOT NULL DEFAULT '', view_json TEXT, usage TEXT NOT NULL DEFAULT '{}',
  withdrawn INTEGER NOT NULL DEFAULT 0,
  created TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE INDEX IF NOT EXISTS revision_run ON revisions(run);
CREATE TABLE IF NOT EXISTS superseded(step INTEGER PRIMARY KEY REFERENCES steps(id));
CREATE TABLE IF NOT EXISTS triggers(
  id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, kind TEXT NOT NULL,
  workflow TEXT NOT NULL, product TEXT NOT NULL, requirement TEXT NOT NULL,
  cron TEXT, enabled INTEGER NOT NULL DEFAULT 1, last_minute TEXT, last_error TEXT,
  created TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE TABLE IF NOT EXISTS trigger_queue(source INTEGER PRIMARY KEY, created TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS trigger_server(id INTEGER PRIMARY KEY CHECK(id=1), stop INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS run_origins(
  run INTEGER PRIMARY KEY REFERENCES runs(id), source INTEGER NOT NULL,
  kind TEXT NOT NULL, name TEXT NOT NULL);
";

impl Store {
    pub fn open(home: &Path) -> Result<Self> {
        fs::create_dir_all(home)?;
        let file = home.join("flow.sqlite");
        let db = Connection::open(&file)?;
        db.busy_timeout(BUSY_WAIT)?;
        db.execute_batch("PRAGMA foreign_keys=ON;")?;
        // Turning a new library to WAL does not wait by itself for another
        // process that is doing the same.
        let deadline = Instant::now() + BUSY_WAIT;
        while let Err(error) = db.execute_batch("PRAGMA journal_mode=WAL;") {
            if error.sqlite_error_code() != Some(ErrorCode::DatabaseBusy) || Instant::now() > deadline
            {
                return Err(error.into());
            }
            thread::sleep(Duration::from_millis(50));
        }
        db.execute_batch(SCHEMA)?;
        let store = Self {
            db,
            file,
            home: home.to_owned(),
        };
        store.migrate_run_definitions()?;
        store.open_conversations()?;
        store.add_webhook_columns()?;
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

    /// The payload of a step's newest event of one kind.
    pub fn last_event(&self, step: i64, kind: &str) -> Result<Option<Value>> {
        let payload: Option<String> = self
            .db
            .query_row(
                "SELECT payload FROM step_events WHERE step=? AND kind=? ORDER BY seq DESC LIMIT 1",
                params![step, kind],
                |r| r.get(0),
            )
            .optional()?;
        Ok(payload.map(|p| serde_json::from_str(&p)).transpose()?)
    }

    /// The cut-off step that `step` takes up.
    pub fn continued(&self, step: i64) -> Result<Option<i64>> {
        Ok(self
            .last_event(step, "step_start")?
            .and_then(|start| start["continues"].as_i64()))
    }

    /// When a step started and, once it has, ended, in seconds since 1970. The
    /// step's own row keeps whole seconds; its first and closing events tell
    /// them apart more finely. The library keeps local time.
    pub fn step_times(&self, step: i64) -> Result<(f64, Option<f64>)> {
        Ok(self.db.query_row(
            "SELECT unixepoch(COALESCE(
                 (SELECT created FROM step_events WHERE step=steps.id ORDER BY seq LIMIT 1),
                 started), 'utc', 'subsec'),
             CASE WHEN finished IS NOT NULL THEN unixepoch(COALESCE(
                 (SELECT created FROM step_events WHERE step=steps.id AND kind='step_end'
                  ORDER BY seq DESC LIMIT 1), finished), 'utc', 'subsec') END
             FROM steps WHERE id=?",
            [step],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    /// Moves the single override an older Weft kept for a run into its
    /// versions. Looked for on every open, as an older one brings the table back.
    fn migrate_run_definitions(&self) -> Result<()> {
        let old = || {
            self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='run_definitions')",
                [],
                |r| r.get::<_, bool>(0),
            )
        };
        if !old()? {
            return Ok(());
        }
        // Another process may be opening the same library: look again once
        // nobody else can write.
        let tx = self.write()?;
        if old()? {
            self.db.execute_batch(
                "INSERT INTO revisions(run,version,parent,source,verdict,reason,view_json)
                 SELECT run,
                   1+coalesce((SELECT max(version) FROM revisions r WHERE r.run=d.run),1),
                   coalesce((SELECT max(version) FROM revisions r WHERE r.run=d.run AND withdrawn=0),1),
                   '用户', '改计划', '应用到本次运行（升级前）', view_json
                 FROM run_definitions d;
                 DROP TABLE run_definitions;",
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Columns the trigger tables did not have while schedules were the only
    /// kind of trigger.
    fn add_webhook_columns(&self) -> Result<()> {
        const ADDED: [(&str, &str, &str); 4] = [
            ("triggers", "token", "TEXT"),
            ("trigger_queue", "body", "TEXT"),
            ("trigger_server", "port", "INTEGER"),
            ("trigger_server", "error", "TEXT"),
        ];
        let missing = |table: &str, column: &str| {
            self.db.query_row(
                "SELECT NOT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
                [table, column],
                |r| r.get::<_, bool>(0),
            )
        };
        for (table, column, kind) in ADDED {
            if !missing(table, column)? {
                continue;
            }
            // As above: another process may be doing the same.
            let tx = self.write()?;
            if missing(table, column)? {
                self.db
                    .execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
            }
            tx.commit()?;
        }
        Ok(())
    }

    /// The version of the plan the run goes by now.
    pub fn plan_version(&self, run: i64) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT coalesce(max(version),1) FROM revisions WHERE run=? AND withdrawn=0",
            [run],
            |r| r.get(0),
        )?)
    }

    /// The definition of a version later than the first.
    pub fn plan(&self, run: i64, version: i64) -> Result<Option<super::WorkflowView>> {
        Ok(self
            .db
            .query_row(
                "SELECT view_json FROM revisions WHERE run=? AND version=?",
                [run, version],
                |r| decode(r.get(0)?),
            )
            .optional()?)
    }

    pub fn revisions(&self, run: i64) -> Result<Vec<Revision>> {
        self.query(
            "SELECT * FROM revisions WHERE run=? ORDER BY id",
            [run],
            |r| {
                Ok(Revision {
                    version: r.get("version")?,
                    parent: r.get("parent")?,
                    source: r.get("source")?,
                    step: r.get("step")?,
                    verdict: r.get("verdict")?,
                    reason: r.get("reason")?,
                    evidence: decode(r.get("evidence")?)?,
                    expected: r.get("expected")?,
                    changes: decode(r.get("changes")?)?,
                    diff: r.get("diff")?,
                    usage: decode(r.get("usage")?)?,
                    withdrawn: r.get("withdrawn")?,
                    created: r.get("created")?,
                    outcome: None,
                })
            },
        )
    }

    /// Whether the failure of this step has been looked at already. One that
    /// was cut short has not.
    pub fn reviewed(&self, step: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM revisions WHERE step=? AND source=? AND verdict!=?)",
            params![step, Author::Ai, Conclusion::Cut],
            |r| r.get(0),
        )?)
    }

    pub(super) fn add_revision(&self, new: &NewRevision, parent: i64) -> Result<Option<i64>> {
        let plan = new
            .plan
            .map(|workflow| serde_json::to_string(&workflow.view()))
            .transpose()?;
        self.db.execute(
            "INSERT INTO revisions(run,version,parent,source,step,verdict,reason,evidence,expected,changes,diff,view_json,usage)
             VALUES(?1,
               CASE WHEN ?11 IS NULL THEN NULL
                 ELSE 1+coalesce((SELECT max(version) FROM revisions WHERE run=?1),1) END,
               ?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                new.run,
                parent,
                new.source,
                new.step,
                new.verdict,
                new.reason,
                new.evidence.to_string(),
                new.expected,
                new.changes.to_string(),
                new.diff,
                plan,
                new.usage.to_string()
            ],
        )?;
        Ok(self.db.query_row(
            "SELECT version FROM revisions WHERE id=?",
            [self.db.last_insert_rowid()],
            |r| r.get(0),
        )?)
    }

    /// Records a review of the failed step. A new plan takes effect with it,
    /// and a call for help leaves the run waiting with it.
    pub fn conclude(&self, new: &NewRevision) -> Result<Option<i64>> {
        let tx = self.write()?;
        let version = self.add_revision(new, self.plan_version(new.run)?)?;
        if let Some(step) = new.step {
            self.event(
                step,
                "review_end",
                json!({"verdict":new.verdict,"reason":new.reason,"version":version}),
            )?;
        }
        if new.verdict == Conclusion::Help {
            self.set_run(new.run, RunStatus::Waiting, Some(Wait::Help))?;
        }
        tx.commit()?;
        Ok(version)
    }

    /// A transaction that holds the write lock from the start. One that reads
    /// first and writes later fails outright, without waiting, if another
    /// process wrote in between.
    pub(super) fn write(&self) -> Result<Transaction<'_>> {
        Ok(Transaction::new_unchecked(
            &self.db,
            TransactionBehavior::Immediate,
        )?)
    }

    fn run_lock(&self, run: i64) -> PathBuf {
        self.home.join("runs").join(format!("{run}.lock"))
    }

    /// Held by the process that executes or changes a run, for as long as it
    /// does.
    pub fn lock_run(&self, run: i64) -> Result<File> {
        // Another command may hold it for a moment while it checks for
        // abandoned runs.
        acquire(
            &self.run_lock(run),
            Duration::from_secs(2),
            &format!("运行 #{run} 正在执行，等它结束或先停止它"),
        )
    }

    /// For what all runs share, such as taking the next run number. Held only
    /// briefly, so whoever finds it taken waits.
    pub fn lock_library(&self) -> Result<File> {
        let file = lock_file(&self.home.join("flow.lock"))?;
        FileExt::lock_exclusive(&file)?;
        Ok(file)
    }

    /// A run marked as running while nobody holds its lock was cut off.
    pub(super) fn recover(&self) -> Result<()> {
        let running: Vec<i64> = self.query(
            "SELECT id FROM runs WHERE status=?1 UNION SELECT run FROM steps WHERE status=?2",
            params![RunStatus::Running, StepStatus::Running],
            |r| r.get(0),
        )?;
        for run in running {
            let Some(_lock) = try_acquire(&self.run_lock(run))? else {
                continue;
            };
            let tx = self.write()?;
            for step in self.query(
                "SELECT id FROM steps WHERE run=? AND status=?",
                params![run, StepStatus::Running],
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
                 WHERE run=?2 AND status=?3",
                params![StepStatus::Interrupted, run, StepStatus::Running],
            )?;
            self.db.execute(
                "UPDATE runs SET status=?1, wait=?2 WHERE id=?3 AND status=?4",
                params![RunStatus::Waiting, Wait::Interrupted, run, RunStatus::Running],
            )?;
            tx.commit()?;
        }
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

    /// Records the trigger that started a run and takes it off the queue.
    pub(super) fn set_origin(&self, run: i64, origin: &Origin) -> Result<()> {
        self.db.execute(
            "INSERT INTO run_origins(run,source,kind,name) VALUES(?,?,?,?)",
            params![run, origin.trigger, origin.kind, origin.name],
        )?;
        self.db.execute(
            "DELETE FROM trigger_queue WHERE source=?",
            [origin.trigger],
        )?;
        self.db.execute(
            "UPDATE triggers SET last_error=NULL WHERE id=?",
            [origin.trigger],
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

    /// The first line of the requirement, after the requirement changed.
    pub fn set_requirement(&self, run: i64, summary: &str) -> Result<()> {
        self.db.execute(
            "UPDATE runs SET requirement=? WHERE id=?",
            params![summary, run],
        )?;
        Ok(())
    }

    /// Retain history while retiring the old suffix of the execution, along
    /// with the plans the AI made in it. What the user applied stays.
    pub fn restart(
        &self,
        run: i64,
        from: i64,
        change: Option<(i64, &super::Workflow, &Value)>,
    ) -> Result<()> {
        let tx = self.write()?;
        let parent = self.plan_version(run)?;
        tx.execute(
            "UPDATE revisions SET withdrawn=1 WHERE run=? AND source=? AND step>=?",
            params![run, Author::Ai, from],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO superseded(step) SELECT id FROM steps WHERE run=? AND id>=?",
            [run, from],
        )?;
        tx.execute(
            "UPDATE runs SET stop=0,allow_extra_usage=0 WHERE id=?",
            [run],
        )?;
        if let Some((proposal, workflow, offered)) = change {
            self.resolve(proposal, "rerun")?;
            let new = NewRevision {
                run,
                source: Author::User,
                step: Some(from),
                verdict: Conclusion::Revise,
                reason: offered["change"]["summary"].as_str().unwrap_or_default(),
                evidence: json!([]),
                expected: "",
                changes: offered["changes"].clone(),
                diff: offered["diff"].as_str().unwrap_or_default(),
                plan: Some(workflow),
                usage: json!({}),
            };
            self.add_revision(&new, parent)?;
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
        db.busy_timeout(BUSY_WAIT)?;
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
        THEN datetime('now','localtime') ELSE updated END) - unixepoch(created)) AS elapsed_seconds,
        (SELECT e.payload FROM steps s JOIN step_events e ON e.step=s.id
         WHERE s.run=runs.id AND e.kind='run_end' AND s.id NOT IN (SELECT step FROM superseded)) AS ending,
        (SELECT json_object('trigger',source,'kind',kind,'name',name)
         FROM run_origins WHERE run=runs.id) AS origin
        FROM runs";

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
            "SELECT *, EXISTS(SELECT 1 FROM superseded WHERE step=steps.id) AS superseded,
             (SELECT payload FROM step_events WHERE step=steps.id AND kind='run_end') AS ending,
             (SELECT payload FROM step_events WHERE step=steps.id AND kind='item') AS item
             FROM steps WHERE run=? ORDER BY id",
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
            json!({"node": step.node,"trigger": step.trigger,"status":step.status,
                "continues": step.continues}),
        )?;
        if let Some(item) = step.item {
            self.event(id, "item", json!(item))?;
        }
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
        if let Some(ending) = finish.ending {
            self.event(step, "run_end", json!(ending))?;
        }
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

    pub(super) fn query<T>(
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

pub(super) fn decode<T: serde::de::DeserializeOwned>(text: String) -> rusqlite::Result<T> {
    serde_json::from_str(&text).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn ending(r: &Row) -> rusqlite::Result<Option<Ending>> {
    r.get::<_, Option<String>>("ending")?.map(decode).transpose()
}

fn run_row(r: &Row) -> rusqlite::Result<Run> {
    let status = r.get("status")?;
    Ok(Run {
        id: r.get("id")?,
        name: r.get("name")?,
        workflow: r.get("workflow")?,
        product: r.get("product")?,
        requirement: r.get("requirement")?,
        base: r.get("base")?,
        branch: r.get("branch")?,
        status,
        wait: r.get("wait")?,
        // A run stopped after that step is not finished yet.
        ending: ending(r)?.filter(|_| status == RunStatus::Done),
        allow_extra_usage: r.get("allow_extra_usage")?,
        created: r.get("created")?,
        updated: r.get("updated")?,
        elapsed_seconds: r.get("elapsed_seconds")?,
        origin: r.get::<_, Option<String>>("origin")?.map(decode).transpose()?,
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
        ending: ending(r)?,
        activity: r.get("activity")?,
        denied: json("denied")?,
        usage: json("usage")?,
        started: r.get("started")?,
        finished: r.get("finished")?,
        item: r.get::<_, Option<String>>("item")?.map(decode).transpose()?,
    })
}
