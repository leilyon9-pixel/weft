//! Starting runs without the user: the rules kept in the run library, what is
//! waiting to start, and the process that watches the clock and listens for
//! requests. A run started this way goes the way `flow start` does, in a process
//! of its own.

use super::{
    Flow, Origin, check, requirement_summary,
    store::{acquire, try_acquire},
    webhook::{self, Listener},
};
use crate::sys;
use anyhow::{Context, Result, anyhow, ensure};
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const SCHEDULE: &str = "定时";
const WEBHOOK: &str = "webhook";

/// Where the server and the runs it starts put their errors.
const LOG: &str = "trigger.log";

/// One rule for starting a workflow.
#[derive(Serialize)]
pub struct AutoStart {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub workflow: String,
    pub product: String,
    pub requirement: String,
    pub cron: Option<String>,
    pub enabled: bool,
    /// Waiting for the run library to be free.
    pub queued: bool,
    /// Why the last attempt did not become a run.
    pub last_error: Option<String>,
    pub created: String,
}

const QUERY: &str = "SELECT *, EXISTS(SELECT 1 FROM trigger_queue q WHERE q.source=triggers.id) AS queued
    FROM triggers";

fn row(r: &Row) -> rusqlite::Result<AutoStart> {
    Ok(AutoStart {
        id: r.get("id")?,
        name: r.get("name")?,
        kind: r.get("kind")?,
        workflow: r.get("workflow")?,
        product: r.get("product")?,
        requirement: r.get("requirement")?,
        cron: r.get("cron")?,
        enabled: r.get("enabled")?,
        queued: r.get("queued")?,
        last_error: r.get("last_error")?,
        created: r.get("created")?,
    })
}

/// Five fields read as local time, each a set of allowed values.
struct Cron {
    minute: u64,
    hour: u64,
    day: u64,
    month: u64,
    weekday: u64,
    /// With both kinds of day limited, either one is enough.
    either_day: bool,
}

impl Cron {
    fn parse(text: &str) -> Result<Self> {
        let fields: Vec<&str> = text.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            return Err(anyhow!("定时表达式要有五段：分 时 日 月 周"));
        };
        let mut days_of_week = Self::field(weekday, 0, 7)?;
        // Sunday goes by either number.
        if days_of_week & (1 << 7) != 0 {
            days_of_week |= 1;
        }
        Ok(Self {
            minute: Self::field(minute, 0, 59)?,
            hour: Self::field(hour, 0, 23)?,
            day: Self::field(day, 1, 31)?,
            month: Self::field(month, 1, 12)?,
            weekday: days_of_week,
            either_day: !day.starts_with('*') && !weekday.starts_with('*'),
        })
    }

    /// A list of `*`, `a` or `a-b`, each with an optional `/step`.
    fn field(text: &str, low: u32, high: u32) -> Result<u64> {
        let bad = || anyhow!("定时表达式里的「{text}」看不懂，这一段的范围是 {low} 到 {high}");
        let number = |n: &str| {
            n.parse::<u32>()
                .ok()
                .filter(|n| (low..=high).contains(n))
                .ok_or_else(bad)
        };
        let mut set = 0;
        for part in text.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, Some(step)),
                None => (part, None),
            };
            let (from, to) = if range == "*" {
                (low, high)
            } else if let Some((from, to)) = range.split_once('-') {
                (number(from)?, number(to)?)
            } else {
                let from = number(range)?;
                // `5/15` counts on from 5.
                (from, if step.is_some() { high } else { from })
            };
            let step = match step {
                Some(step) => step.parse::<usize>().ok().filter(|n| *n > 0).ok_or_else(bad)?,
                None => 1,
            };
            if from > to {
                return Err(bad());
            }
            for value in (from..=to).step_by(step) {
                set |= 1 << value;
            }
        }
        Ok(set)
    }

    fn matches(&self, [minute, hour, day, month, weekday]: [u32; 5]) -> bool {
        let has = |set: u64, value: u32| set & (1 << value) != 0;
        let day = if self.either_day {
            has(self.day, day) || has(self.weekday, weekday)
        } else {
            has(self.day, day) && has(self.weekday, weekday)
        };
        day && has(self.minute, minute) && has(self.hour, hour) && has(self.month, month)
    }
}

impl Flow {
    /// Adds an enabled schedule.
    pub fn add_schedule(
        &self,
        name: Option<&str>,
        workflow: &Path,
        product: &Path,
        requirement: &str,
        cron: &str,
    ) -> Result<i64> {
        Cron::parse(cron)?;
        self.add_auto_start(name, workflow, product, requirement, SCHEDULE, Some(cron), None)
    }

    /// Adds an enabled webhook. The token returned is not shown again.
    pub fn add_webhook(
        &self,
        name: Option<&str>,
        workflow: &Path,
        product: &Path,
        requirement: &str,
    ) -> Result<(i64, String)> {
        let token = webhook::new_token()?;
        let id = self.add_auto_start(
            name,
            workflow,
            product,
            requirement,
            WEBHOOK,
            None,
            Some(&token),
        )?;
        Ok((id, token))
    }

    /// Adds an enabled rule, after the checks a start would make.
    #[allow(clippy::too_many_arguments)]
    fn add_auto_start(
        &self,
        name: Option<&str>,
        workflow: &Path,
        product: &Path,
        requirement: &str,
        kind: &str,
        cron: Option<&str>,
        token: Option<&str>,
    ) -> Result<i64> {
        requirement_summary(requirement)?;
        let workflow = std::path::absolute(workflow)?;
        let definition = check(&workflow, Some(product))?;
        let product = sys::git_root(product)?;
        self.store.db.execute(
            "INSERT INTO triggers(name,kind,workflow,product,requirement,cron,token)
             VALUES(?,?,?,?,?,?,?)",
            params![
                name.unwrap_or(&definition.name),
                kind,
                workflow.to_string_lossy(),
                product.to_string_lossy(),
                requirement,
                cron,
                token
            ],
        )?;
        Ok(self.store.db.last_insert_rowid())
    }

    pub fn auto_starts(&self) -> Result<Vec<AutoStart>> {
        self.store.query(&format!("{QUERY} ORDER BY id"), [], row)
    }

    pub fn auto_start(&self, id: i64) -> Result<AutoStart> {
        self.store
            .db
            .query_row(&format!("{QUERY} WHERE id=?"), [id], row)
            .optional()?
            .with_context(|| format!("没有触发器 #{id}"))
    }

    /// Disabling also drops what was waiting to start.
    pub fn enable_auto_start(&self, id: i64, enabled: bool) -> Result<()> {
        self.auto_start(id)?;
        let tx = self.store.db.unchecked_transaction()?;
        tx.execute(
            "UPDATE triggers SET enabled=? WHERE id=?",
            params![enabled, id],
        )?;
        if !enabled {
            tx.execute("DELETE FROM trigger_queue WHERE source=?", [id])?;
        }
        Ok(tx.commit()?)
    }

    pub fn delete_auto_start(&self, id: i64) -> Result<()> {
        self.auto_start(id)?;
        let tx = self.store.db.unchecked_transaction()?;
        tx.execute("DELETE FROM trigger_queue WHERE source=?", [id])?;
        tx.execute("DELETE FROM triggers WHERE id=?", [id])?;
        Ok(tx.commit()?)
    }

    /// One already waiting stands for this one too.
    fn enqueue(&self, id: i64) -> Result<()> {
        self.store.db.execute(
            "INSERT OR IGNORE INTO trigger_queue(source,created)
             VALUES(?,datetime('now','localtime'))",
            [id],
        )?;
        Ok(())
    }

    /// Whether `token` opens this webhook. One that is missing or disabled
    /// opens to nothing.
    pub(super) fn admits(&self, id: i64, token: &str) -> Result<bool> {
        let kept: Option<String> = self
            .store
            .db
            .query_row(
                "SELECT token FROM triggers WHERE id=? AND enabled",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(kept.is_some_and(|kept| webhook::same(&kept, token)))
    }

    /// Queues a request for a webhook. `false` if one is waiting already,
    /// which keeps its place and its body.
    pub(super) fn receive(&self, id: i64, body: &str) -> Result<bool> {
        let added = self.store.db.execute(
            "INSERT OR IGNORE INTO trigger_queue(source,body,created)
             SELECT id,?,datetime('now','localtime') FROM triggers WHERE id=? AND enabled",
            params![Some(body).filter(|body| !body.is_empty()), id],
        )?;
        Ok(added > 0)
    }

    /// The port webhooks are taken on.
    pub fn webhook_port(&self) -> Result<u16> {
        let set: Option<u16> = self
            .store
            .db
            .query_row("SELECT port FROM trigger_server WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        Ok(set.unwrap_or(webhook::DEFAULT_PORT))
    }

    pub fn set_webhook_port(&self, port: u16) -> Result<()> {
        ensure!(port > 0, "端口的范围是 1 到 65535");
        self.store.db.execute(
            "INSERT INTO trigger_server(id,stop,port) VALUES(1,0,?)
             ON CONFLICT(id) DO UPDATE SET port=excluded.port",
            [port],
        )?;
        Ok(())
    }

    /// Why the server is not listening though a webhook needs it to.
    pub fn webhook_error(&self) -> Result<Option<String>> {
        Ok(self
            .store
            .db
            .query_row("SELECT error FROM trigger_server WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()?
            .flatten())
    }

    /// Opens, moves or closes the listener to match the rules as they are.
    fn listen(&self, listener: &mut Option<Listener>) -> Result<()> {
        let needed: bool = self.store.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM triggers WHERE enabled AND token IS NOT NULL)",
            [],
            |r| r.get(0),
        )?;
        let port = self.webhook_port()?;
        let mut error = None;
        if !needed {
            *listener = None;
        } else if listener.as_ref().is_none_or(|open| open.port() != port) {
            // The old one is let go first.
            *listener = None;
            match Listener::open(&self.home, port) {
                Ok(open) => *listener = Some(open),
                Err(e) => error = Some(format!("{e:#}")),
            }
        }
        // Written only when it changes: every write wakes the window.
        self.store.db.execute(
            "UPDATE trigger_server SET error=?1 WHERE id=1 AND error IS NOT ?1",
            [error],
        )?;
        Ok(())
    }

    /// Starts a trigger now, or leaves it queued if another triggered run is
    /// executing, which is `None`.
    pub fn fire(&self, id: i64, report: &dyn Fn(&str)) -> Result<Option<i64>> {
        self.auto_start(id)?;
        self.enqueue(id)?;
        self.dispatch(id, report)
    }

    /// Held while a run that a trigger started is first executing: one such
    /// run at a time, whatever the user is running.
    fn slot_lock(&self) -> PathBuf {
        self.home.join("trigger-run.lock")
    }

    /// Turns what is queued for a trigger into a run and executes it. `None`
    /// if nothing is queued or another triggered run is executing, which
    /// leaves it queued.
    pub fn dispatch(&self, id: i64, report: &dyn Fn(&str)) -> Result<Option<i64>> {
        // The server holds it for a moment to see whether it is free.
        let Ok(_slot) = acquire(&self.slot_lock(), Duration::from_secs(2), "") else {
            return Ok(None);
        };
        let rule = self.auto_start(id)?;
        if !rule.queued {
            return Ok(None);
        }
        let origin = Origin {
            trigger: id,
            kind: rule.kind,
            name: rule.name,
        };
        let body: Option<String> = self
            .store
            .db
            .query_row(
                "SELECT body FROM trigger_queue WHERE source=?",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let requirement = match &body {
            Some(body) => webhook::with_body(&rule.requirement, body),
            None => rule.requirement,
        };
        let started = self.start_from(
            Path::new(&rule.workflow),
            Path::new(&rule.product),
            &requirement,
            Some(&origin),
            report,
        );
        // Still queued after an error means no run came of it. Trying again
        // would fail the same way, so it is dropped and the reason kept.
        if let Err(error) = &started
            && self.auto_start(id).is_ok_and(|rule| rule.queued)
        {
            self.store
                .db
                .execute("DELETE FROM trigger_queue WHERE source=?", [id])?;
            self.store.db.execute(
                "UPDATE triggers SET last_error=? WHERE id=?",
                params![format!("{error:#}"), id],
            )?;
        }
        started
    }

    /// Queues every schedule that names the local minute `now` falls in. A
    /// minute nobody looked at is not made up for.
    pub fn tick(&self, now: SystemTime) -> Result<()> {
        let seconds = now.duration_since(UNIX_EPOCH)?.as_secs() as i64;
        let (minute, parts) = self.store.db.query_row(
            "SELECT strftime('%Y-%m-%d %H:%M',?1,'unixepoch','localtime'),
                    strftime('%M %H %d %m %w',?1,'unixepoch','localtime')",
            [seconds],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?;
        let parts: Vec<u32> = parts
            .split(' ')
            .map(str::parse)
            .collect::<Result<_, _>>()?;
        let parts: [u32; 5] = parts.try_into().map_err(|_| anyhow!("本机时间读不出来"))?;
        // Later than the last one only: an hour the clock repeats does not
        // fire twice.
        let due: Vec<(i64, String)> = self.store.query(
            "SELECT id,cron FROM triggers
             WHERE enabled AND cron IS NOT NULL AND (last_minute IS NULL OR last_minute<?)",
            [&minute],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        for (id, cron) in due {
            if Cron::parse(&cron)?.matches(parts) {
                let tx = self.store.db.unchecked_transaction()?;
                self.enqueue(id)?;
                tx.execute(
                    "UPDATE triggers SET last_minute=? WHERE id=?",
                    params![minute, id],
                )?;
                tx.commit()?;
            }
        }
        Ok(())
    }

    /// Whether there is anything for a server to do.
    fn has_triggers(&self) -> Result<bool> {
        Ok(self.store.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM triggers WHERE enabled)
                 OR EXISTS(SELECT 1 FROM trigger_queue)",
            [],
            |r| r.get(0),
        )?)
    }

    fn server_lock(&self) -> PathBuf {
        self.home.join("trigger.lock")
    }

    pub fn serving(&self) -> Result<bool> {
        Ok(try_acquire(&self.server_lock())?.is_none())
    }

    fn set_server_stop(&self, stop: bool) -> Result<()> {
        self.store.db.execute(
            "INSERT INTO trigger_server(id,stop) VALUES(1,?)
             ON CONFLICT(id) DO UPDATE SET stop=excluded.stop",
            [stop],
        )?;
        Ok(())
    }

    /// Starts the server for this library in the background if it is needed and
    /// not there. It outlives the caller, so only a process whose children may
    /// do that is to call this: not a node or a conversation.
    pub fn start_server_if_needed(&self) -> Result<()> {
        if !self.has_triggers()? || self.serving()? {
            return Ok(());
        }
        self.server_command(&["serve"])?
            .stderr(Stdio::null())
            .spawn()
            .context("触发器常驻进程启动失败")?;
        Ok(())
    }

    /// `weft-cli flow trigger ...` on this same library.
    fn server_command(&self, args: &[&str]) -> Result<std::process::Command> {
        let mut cmd = sys::command(sys::cli_exe()?);
        cmd.args(["flow", "trigger"])
            .args(args)
            .current_dir(&self.home)
            .env("WEFT_FLOW_HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        Ok(cmd)
    }

    /// Watches the clock and starts what is due, until told to stop or nothing
    /// is left to watch. One per library.
    pub fn serve_triggers(&self) -> Result<()> {
        let _lock = acquire(
            &self.server_lock(),
            Duration::from_secs(1),
            "触发器常驻进程已经在运行",
        )?;
        self.set_server_stop(false)?;
        // The run being executed for a trigger. It is a process of its own and
        // carries on if this one ends.
        let mut child: Option<Child> = None;
        let mut listener: Option<Listener> = None;
        let mut looked: Option<Instant> = None;
        loop {
            // Requests are taken often, the rest twice a second.
            if let Some(open) = &listener {
                open.accept();
            }
            if looked.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            looked = Some(Instant::now());
            let stop: bool = self.store.db.query_row(
                "SELECT stop FROM trigger_server WHERE id=1",
                [],
                |r| r.get(0),
            )?;
            if stop || !self.has_triggers()? {
                return Ok(());
            }
            self.listen(&mut listener)?;
            self.tick(SystemTime::now())?;
            if let Some(running) = &mut child
                && running.try_wait()?.is_some()
            {
                child = None;
            }
            if child.is_none() && try_acquire(&self.slot_lock())?.is_some() {
                let next: Option<i64> = self
                    .store
                    .db
                    .query_row(
                        "SELECT source FROM trigger_queue ORDER BY created,source LIMIT 1",
                        [],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = next {
                    let log = File::options()
                        .create(true)
                        .append(true)
                        .open(self.home.join(LOG))?;
                    child = Some(
                        self.server_command(&["dispatch", &id.to_string()])?
                            .stderr(log)
                            .spawn()
                            .context("无法启动触发的运行")?,
                    );
                }
            }
        }
    }

    /// Tells the server to end and waits until it has. Runs it started go on.
    pub fn stop_server(&self) -> Result<()> {
        self.set_server_stop(true)?;
        acquire(
            &self.server_lock(),
            Duration::from_secs(10),
            "触发器常驻进程没有退出",
        )?;
        ensure!(!self.serving()?, "触发器常驻进程又启动了");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_fields() -> Result<()> {
        // Minute, hour, day, month, weekday.
        let at = |cron: &str, parts| Cron::parse(cron).map(|c| c.matches(parts));
        assert!(at("* * * * *", [0, 0, 1, 1, 0])?);
        assert!(at("*/15 9-17 * * 1-5", [45, 17, 8, 3, 5])?);
        assert!(!at("*/15 9-17 * * 1-5", [44, 17, 8, 3, 5])?);
        assert!(!at("*/15 9-17 * * 1-5", [45, 17, 8, 3, 6])?);
        assert!(at("5/20,1 * * * *", [45, 0, 1, 1, 0])?);
        assert!(at("5/20,1 * * * *", [1, 0, 1, 1, 0])?);
        assert!(at("0 0 * * 7", [0, 0, 8, 3, 0])?);
        // Both kinds of day given: either will do.
        assert!(at("0 0 13 * 5", [0, 0, 13, 3, 1])?);
        assert!(at("0 0 13 * 5", [0, 0, 6, 3, 5])?);
        assert!(!at("0 0 13 * 5", [0, 0, 6, 3, 1])?);
        for bad in ["* * * *", "60 * * * *", "* * 0 * *", "5-1 * * * *", "*/0 * * * *", "a * * * *"] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
        Ok(())
    }

    #[test]
    fn a_library_from_before_webhooks_keeps_its_schedules() -> Result<()> {
        let home = tempfile::tempdir()?;
        let flow = Flow::open_in(home.path().into())?;
        flow.store.db.execute_batch(
            "INSERT INTO triggers(name,kind,workflow,product,requirement,cron)
             VALUES('晨检','定时','w','p','r','0 9 * * *');
             INSERT INTO trigger_server(id,stop) VALUES(1,0);
             ALTER TABLE triggers DROP COLUMN token;
             ALTER TABLE trigger_queue DROP COLUMN body;
             ALTER TABLE trigger_server DROP COLUMN port;
             ALTER TABLE trigger_server DROP COLUMN error;",
        )?;
        drop(flow);
        let flow = Flow::open_in(home.path().into())?;
        assert_eq!(flow.auto_start(1)?.cron.as_deref(), Some("0 9 * * *"));
        assert_eq!(flow.webhook_port()?, 8737);
        flow.enqueue(1)?;
        assert!(flow.auto_start(1)?.queued);
        Ok(())
    }

    #[test]
    fn a_due_minute_queues_once_and_missed_ones_are_left() -> Result<()> {
        let home = tempfile::tempdir()?;
        let flow = Flow::open_in(home.path().into())?;
        flow.store.db.execute(
            "INSERT INTO triggers(name,kind,workflow,product,requirement,cron)
             VALUES('晨检',?,'w','p','r','0 9 * * *')",
            [SCHEDULE],
        )?;
        // Local times, whatever the machine's zone is.
        let at = |local: &str| -> Result<SystemTime> {
            let seconds: i64 =
                flow.store
                    .db
                    .query_row("SELECT unixepoch(?,'utc')", [local], |r| r.get(0))?;
            Ok(UNIX_EPOCH + Duration::from_secs(seconds as u64))
        };
        let queued = || -> Result<bool> { Ok(flow.auto_start(1)?.queued) };
        let clear = || flow.store.db.execute("DELETE FROM trigger_queue", []);

        flow.tick(at("2026-03-02 08:59:59")?)?;
        assert!(!queued()?);
        flow.tick(at("2026-03-02 09:00:00")?)?;
        assert!(queued()?);
        // The same minute again, after the run has taken it.
        clear()?;
        flow.tick(at("2026-03-02 09:00:30")?)?;
        assert!(!queued()?);
        // Asleep over the next day's time.
        flow.tick(at("2026-03-03 09:01:00")?)?;
        assert!(!queued()?);
        flow.tick(at("2026-03-04 09:00:00")?)?;
        assert!(queued()?);
        // A disabled one is left alone and loses its place in the queue.
        flow.enable_auto_start(1, false)?;
        assert!(!queued()?);
        flow.tick(at("2026-03-05 09:00:00")?)?;
        assert!(!queued()?);
        Ok(())
    }
}
