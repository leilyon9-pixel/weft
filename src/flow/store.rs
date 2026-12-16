use anyhow::{Context, Result, anyhow};
use fs2::FileExt;
use rusqlite::{
    Connection, OptionalExtension, Row, ToSql, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use serde::{Serialize, Serializer};
use serde_json::Value;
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
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($variant),+ }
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
    pub created: String,
    pub updated: String,
}

#[derive(Serialize)]
pub struct Step {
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
    fn recover(&self) -> Result<()> {
        let file = self.lock_file()?;
        if FileExt::try_lock_exclusive(&file).is_err() {
            return Ok(());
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

    pub fn runs(&self) -> Result<Vec<Run>> {
        self.query("SELECT * FROM runs ORDER BY id DESC", [], run_row)
    }

    pub fn run(&self, id: i64) -> Result<Run> {
        self.db
            .query_row("SELECT * FROM runs WHERE id=?", [id], run_row)
            .optional()?
            .with_context(|| format!("没有运行 #{id}"))
    }

    pub fn steps(&self, run: i64) -> Result<Vec<Step>> {
        self.query(
            "SELECT * FROM steps WHERE run=? ORDER BY id",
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
        self.db.execute(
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
    })
}

fn step_row(r: &Row) -> rusqlite::Result<Step> {
    let json = |name: &str| -> rusqlite::Result<Value> {
        Ok(serde_json::from_str(&r.get::<_, String>(name)?).unwrap_or_default())
    };
    Ok(Step {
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
