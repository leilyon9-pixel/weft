use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};
use tempfile::{Builder, NamedTempFile};

#[cfg(test)]
mod tests;

const CONTEXT_LIMIT: usize = 24 * 1024;
const CONTEXT_NOTICE_BYTES: usize = 160;
const CONTEXT_ITEM_LIMIT: usize = 4096;

pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}

pub fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = git_output(command("git").current_dir(dir).args(args))?;
    Ok(String::from_utf8_lossy(&output).trim_end().to_owned())
}

/// Runs a prepared Git command and returns what it printed.
pub fn git_output(cmd: &mut Command) -> Result<Vec<u8>> {
    let result = cmd.output().context("无法启动 Git")?;
    ensure!(
        result.status.success(),
        "git {}: {}",
        cmd.get_args().next().unwrap_or_default().display(),
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(result.stdout)
}

pub fn data_dir() -> Result<PathBuf> {
    Ok(directories::BaseDirs::new()
        .context("找不到本地数据目录")?
        .data_local_dir()
        .join("PiNode"))
}

#[derive(Clone)]
pub struct Node {
    pub id: i64,
    pub parent: Option<i64>,
    pub kind: String,
    pub title: String,
    pub x: f32,
    pub y: f32,
    pub base: String,
    pub snapshot: String,
    pub status: String,
    pub route: String,
    pub reply: String,
    pub decision: String,
    pub decision_scope: DecisionScope,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DecisionScope {
    Task,
    Module,
}

impl DecisionScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Module => "module",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContextSourceKind {
    Ancestor,
    TaskDecision,
    ModuleDecision,
    ModuleRule,
    BudgetNotice,
}

impl ContextSourceKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ancestor => "ancestor",
            Self::TaskDecision => "task_decision",
            Self::ModuleDecision => "module_decision",
            Self::ModuleRule => "module_rule",
            Self::BudgetNotice => "budget_notice",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "ancestor" => Ok(Self::Ancestor),
            "task_decision" => Ok(Self::TaskDecision),
            "module_decision" => Ok(Self::ModuleDecision),
            "module_rule" => Ok(Self::ModuleRule),
            "budget_notice" => Ok(Self::BudgetNotice),
            _ => bail!("未知上下文来源类型：{value}"),
        }
    }
}

pub struct ContextSource {
    pub kind: ContextSourceKind,
    pub node_id: i64,
    pub title: String,
    pub text: String,
}

pub struct TurnContext {
    pub input: String,
    pub sources: Option<Vec<ContextSource>>,
}

pub struct Project {
    pub db: Connection,
    pub root: PathBuf,
    pub runs: PathBuf,
    session: Arc<Session>,
}

struct Session {
    owner: NamedTempFile,
    _gui: Option<fs::File>,
    _workspace: fs::File,
}

impl Session {
    fn owner_name(&self) -> &str {
        self.owner.path().file_name().unwrap().to_str().unwrap()
    }
}

impl Project {
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_for(dir, true)
    }

    pub fn open_cli(dir: &Path) -> Result<Self> {
        Self::open_for(dir, false)
    }

    fn open_for(dir: &Path, gui: bool) -> Result<Self> {
        let root = PathBuf::from(git(dir, &["rev-parse", "--show-toplevel"])?);
        let head =
            git(&root, &["rev-parse", "--verify", "HEAD"]).context("工程需要至少一次 Git 提交")?;
        let common = PathBuf::from(git(
            &root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?);
        let storage = common.join("pinode-v1");
        fs::create_dir_all(&storage)?;
        // Older PiNode releases take an exclusive lock here and reset every
        // running turn at startup. Shared locks keep those releases out.
        let workspace = Self::open_lock(&storage.join("workspace.lock"))?;
        FileExt::try_lock_shared(&workspace)
            .context("此工程已在旧版 PiNode 中打开，请关闭旧窗口并使用新版重开")?;
        let gui = if gui {
            let lock = Self::open_lock(&storage.join("gui.lock"))?;
            FileExt::try_lock_exclusive(&lock).context("此工程已在另一个 PiNode 窗口中打开")?;
            Some(lock)
        } else {
            None
        };
        let sessions = storage.join("sessions");
        fs::create_dir_all(&sessions)?;
        let owner = Builder::new()
            .prefix("session-")
            .rand_bytes(16)
            .tempfile_in(sessions)?;
        FileExt::try_lock_exclusive(owner.as_file())?;
        let data = data_dir()?;
        let db = Self::open_database(&storage, &root, &head, &data)?;
        let key: String = db.query_row("SELECT id FROM meta", [], |r| r.get(0))?;
        let p = Self {
            db,
            root,
            runs: data.join("worktrees").join(key),
            session: Arc::new(Session {
                owner,
                _gui: gui,
                _workspace: workspace,
            }),
        };
        p.recover_interrupted()?;
        Ok(p)
    }

    fn open_lock(path: &Path) -> io::Result<fs::File> {
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
    }

    fn open_database(storage: &Path, root: &Path, head: &str, data: &Path) -> Result<Connection> {
        // Serialize startup, including the first switch to WAL on an empty or
        // legacy database, which happens before the migration transaction.
        let setup = Self::open_lock(&storage.join("setup.lock"))?;
        FileExt::lock_exclusive(&setup)?;
        let db = Connection::open(storage.join("graph.sqlite"))?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;")?;
        let transaction = Transaction::new_unchecked(&db, TransactionBehavior::Immediate)?;
        transaction.execute_batch("CREATE TABLE IF NOT EXISTS meta(id TEXT PRIMARY KEY);
            INSERT INTO meta SELECT lower(hex(randomblob(12))) WHERE NOT EXISTS(SELECT 1 FROM meta);
            CREATE TABLE IF NOT EXISTS nodes(
              id INTEGER PRIMARY KEY, parent INTEGER REFERENCES nodes(id), kind TEXT NOT NULL,
              title TEXT NOT NULL, x REAL NOT NULL,y REAL NOT NULL,base TEXT NOT NULL,
              snapshot TEXT NOT NULL DEFAULT '',status TEXT NOT NULL DEFAULT '',route TEXT NOT NULL DEFAULT '',
              reply TEXT NOT NULL DEFAULT '',decision TEXT NOT NULL DEFAULT '',context TEXT NOT NULL DEFAULT '',
              decision_scope TEXT NOT NULL DEFAULT 'module' CHECK(decision_scope IN ('task', 'module')),
              turn_owner TEXT);
            CREATE INDEX IF NOT EXISTS node_parent ON nodes(parent);
            CREATE TABLE IF NOT EXISTS links(src INTEGER REFERENCES nodes(id), dst INTEGER REFERENCES nodes(id), PRIMARY KEY(src,dst));
            CREATE TABLE IF NOT EXISTS turn_context_sources(
              turn_id INTEGER NOT NULL REFERENCES nodes(id), source_order INTEGER NOT NULL,
              kind TEXT NOT NULL, node_id INTEGER NOT NULL, title TEXT NOT NULL, text TEXT NOT NULL,
              PRIMARY KEY(turn_id,source_order));
            CREATE TABLE IF NOT EXISTS events(node INTEGER REFERENCES nodes(id),body TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS module_sources(
                node INTEGER PRIMARY KEY REFERENCES nodes(id), origin TEXT NOT NULL UNIQUE, report TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS release_plan(id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL);")?;
        for (column, migration) in [
            (
                "decision_scope",
                "ALTER TABLE nodes ADD COLUMN decision_scope TEXT NOT NULL DEFAULT 'module'
                 CHECK(decision_scope IN ('task', 'module'));",
            ),
            (
                "turn_owner",
                "ALTER TABLE nodes ADD COLUMN turn_owner TEXT;",
            ),
        ] {
            let present: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('nodes') WHERE name=?1)",
                [column],
                |r| r.get(0),
            )?;
            if !present {
                transaction.execute_batch(migration)?;
            }
        }
        transaction.execute_batch(
            "CREATE INDEX IF NOT EXISTS running_turn_owner
            ON nodes(turn_owner) WHERE status='运行中';",
        )?;
        let count: i64 = transaction.query_row("SELECT count(*) FROM nodes", [], |r| r.get(0))?;
        let demo = root == data.join("demo-game");
        if demo && count == 0 {
            Self::insert(&transaction, None, "Module", "核心玩法", head, "", "")?;
        }
        if demo && count <= 1 {
            let module: i64 = transaction.query_row(
                "SELECT id FROM nodes WHERE kind='Module' AND parent IS NULL",
                [],
                |r| r.get(0),
            )?;
            transaction.execute(
                "UPDATE nodes SET title='战斗系统', decision=? WHERE id=?",
                params!["重击停顿由 src/lib.rs 的 hit_stop_frames 管理。", module],
            )?;
            Self::insert(
                &transaction,
                Some(module),
                "Task",
                "比较两种重击停顿",
                head,
                "",
                "",
            )?;
        }
        transaction.commit()?;
        Ok(db)
    }

    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .db
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    pub fn keep_session_alive(&self) -> impl Send + use<> {
        self.session.clone()
    }

    pub fn recover_interrupted(&self) -> Result<bool> {
        let owners = self.db.prepare(
            "SELECT DISTINCT turn_owner FROM nodes WHERE status='运行中' AND turn_owner IS NOT ?1",
        )?.query_map([self.session.owner_name()], |r| r.get::<_, Option<String>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut changed = false;
        for owner in owners {
            let mut stale_path = None;
            let mut stale_lock = None;
            if let Some(name) = &owner {
                ensure!(
                    name.strip_prefix("session-").is_some_and(|suffix| {
                        suffix.len() == 16
                            && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    }),
                    "无效的执行会话标识"
                );
                let path = self.session.owner.path().with_file_name(name);
                match fs::OpenOptions::new().read(true).write(true).open(&path) {
                    Ok(file) => match FileExt::try_lock_exclusive(&file) {
                        Ok(()) => {
                            stale_path = Some(path);
                            stale_lock = Some(file);
                        }
                        Err(error)
                            if error.raw_os_error()
                                == fs2::lock_contended_error().raw_os_error() =>
                        {
                            continue;
                        }
                        Err(error) => return Err(error).context("检查执行会话失败"),
                    },
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("读取执行会话失败"),
                }
            }
            changed |= self.db.execute(
                "UPDATE nodes SET status='中断', turn_owner=NULL
                WHERE status='运行中' AND turn_owner IS ?1",
                [owner],
            )? != 0;
            drop(stale_lock);
            if let Some(path) = stale_path {
                let _ = fs::remove_file(path);
            }
        }
        Ok(changed)
    }

    pub fn nodes(&self) -> Result<Vec<Node>> {
        Self::read_nodes(&self.db)
    }

    fn read_nodes(db: &Connection) -> Result<Vec<Node>> {
        let mut stmt = db.prepare("SELECT id,parent,kind,title,x,y,base,snapshot,status,route,reply,decision,decision_scope FROM nodes ORDER BY id")?;
        Ok(stmt
            .query_map([], |r| {
                Ok(Node {
                    id: r.get(0)?,
                    parent: r.get(1)?,
                    kind: r.get(2)?,
                    title: r.get(3)?,
                    x: r.get(4)?,
                    y: r.get(5)?,
                    base: r.get(6)?,
                    snapshot: r.get(7)?,
                    status: r.get(8)?,
                    route: r.get(9)?,
                    reply: r.get(10)?,
                    decision: r.get(11)?,
                    decision_scope: if r.get_ref(12)?.as_str()? == "task" {
                        DecisionScope::Task
                    } else {
                        DecisionScope::Module
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }
    pub(crate) fn insert(
        db: &Connection,
        parent: Option<i64>,
        kind: &str,
        title: &str,
        base: &str,
        route: &str,
        context: &str,
    ) -> Result<i64> {
        ensure!(!title.trim().is_empty(), "请填写节点内容");
        let (x, y) = if kind == "Module" {
            // Use the same free slots for imported and hand-created modules.
            let mut stmt = db.prepare("SELECT x,y FROM nodes WHERE kind='Module'")?;
            let occupied = stmt
                .query_map([], |r| Ok((r.get::<_, f32>(0)?, r.get::<_, f32>(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut slot = 0;
            loop {
                let x = 32. + (slot % 3) as f32 * 276.;
                let y = 56. + (slot / 3) as f32 * 108.;
                slot += 1;
                if occupied
                    .iter()
                    .all(|&(a, b)| (a - x).abs() >= 208. || (b - y).abs() >= 68.)
                {
                    break (x, y);
                }
            }
        } else {
            let n: i64 = db.query_row(
                "SELECT count(*) FROM nodes WHERE parent IS ?1",
                [parent],
                |r| r.get(0),
            )?;
            ((32 + (n % 3) * 208) as f32, (56 + (n / 3) * 112) as f32)
        };
        let status = if kind == "Turn" { "运行中" } else { "" };
        db.execute("INSERT INTO nodes(parent,kind,title,x,y,base,route,status,context) VALUES(?,?,?,?,?,?,?,?,?)",
            params![parent,kind,title.trim(),x,y,base,route,status,context])?;
        Ok(db.last_insert_rowid())
    }
    pub fn add(&self, parent: Option<&Node>, title: &str) -> Result<i64> {
        let base = match parent.filter(|n| n.kind == "Task") {
            Some(n) => n.base.clone(),
            None => git(&self.root, &["rev-parse", "HEAD"])?,
        };
        let transaction = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        if let Some(p) = parent {
            ensure!(p.kind != "Turn", "对话节点仅可派生新对话");
            let has_turn: bool = transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM nodes WHERE parent=? AND kind='Turn')",
                [p.id],
                |r| r.get(0),
            )?;
            ensure!(!has_turn, "此任务已有执行历史，请从上级创建另一个任务");
        }
        let id = Self::insert(
            &transaction,
            parent.map(|n| n.id),
            if parent.is_none() { "Module" } else { "Task" },
            title,
            &base,
            "",
            "",
        )?;
        transaction.commit()?;
        Ok(id)
    }
    fn lineage(nodes: &[Node], start: i64) -> Result<Vec<&Node>> {
        let mut path = Vec::new();
        let mut id = Some(start);
        while let Some(v) = id {
            let n = nodes.iter().find(|n| n.id == v).context("节点不存在")?;
            ensure!(path.len() < nodes.len(), "节点存在循环父级");
            path.push(n);
            id = n.parent;
        }
        path.reverse();
        Ok(path)
    }

    fn context_sources(nodes: &[Node], path: &[&Node]) -> Result<Vec<ContextSource>> {
        let module_id = path[0].id;
        let task_id = path.iter().rfind(|n| n.kind == "Task").map(|n| n.id);
        let mut module_sources = Vec::new();
        let mut task_sources = Vec::new();
        for node in nodes.iter().filter(|node| !node.decision.is_empty()) {
            if node.kind == "Module" && node.id == module_id {
                module_sources.push(ContextSource {
                    kind: ContextSourceKind::ModuleRule,
                    node_id: node.id,
                    title: node.title.clone(),
                    text: format!("模块约定（来自 #{}）：{}\n", node.id, node.decision),
                });
            } else if node.kind == "Turn" && node.status == "已完成" {
                let owner = Self::lineage(nodes, node.id)?;
                if owner[0].id != module_id {
                    continue;
                }
                match node.decision_scope {
                    DecisionScope::Module => module_sources.push(ContextSource {
                        kind: ContextSourceKind::ModuleDecision,
                        node_id: node.id,
                        title: node.title.clone(),
                        text: format!("模块约定（来自 #{}）：{}\n", node.id, node.decision),
                    }),
                    DecisionScope::Task => {
                        let owner_task = owner.iter().rfind(|n| n.kind == "Task").map(|n| n.id);
                        if task_id.is_some() && owner_task == task_id {
                            task_sources.push(ContextSource {
                                kind: ContextSourceKind::TaskDecision,
                                node_id: node.id,
                                title: node.title.clone(),
                                text: format!("任务结论（来自 #{}）：{}\n", node.id, node.decision),
                            });
                        }
                    }
                }
            }
        }
        module_sources.extend(task_sources);
        let ancestry_start = module_sources.len();
        module_sources.extend(path.iter().map(|node| {
            let mut text = format!("{} #{}：{}\n", node.kind, node.id, node.title);
            if !node.reply.is_empty() {
                let mut reply = node.reply.chars();
                text.push_str("结果：");
                text.extend(reply.by_ref().take(2400));
                text.push('\n');
                if reply.next().is_some() {
                    text.push_str("[PiNode：仅保留结果的前 2400 个字符。]\n");
                }
            }
            ContextSource {
                kind: ContextSourceKind::Ancestor,
                node_id: node.id,
                title: node.title.clone(),
                text,
            }
        }));
        Ok(Self::limit_context(module_sources, path, ancestry_start))
    }

    fn limit_context(
        mut sources: Vec<ContextSource>,
        path: &[&Node],
        ancestry_start: usize,
    ) -> Vec<ContextSource> {
        if sources
            .iter()
            .map(|source| source.text.len())
            .sum::<usize>()
            <= CONTEXT_LIMIT
        {
            return sources;
        }

        let nearest_task = path.iter().rposition(|node| node.kind == "Task");
        let mut priority = vec![(ancestry_start, 1024)];
        if let Some(task) = nearest_task {
            priority.push((ancestry_start + task, 1024));
        }
        if let Some(rule) = sources[..ancestry_start]
            .iter()
            .position(|source| source.kind == ContextSourceKind::ModuleRule)
        {
            priority.push((rule, CONTEXT_ITEM_LIMIT));
        }
        let mut decisions = (0..ancestry_start)
            .rev()
            .filter(|&index| sources[index].kind != ContextSourceKind::ModuleRule);
        let mut turns = path
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, node)| node.kind == "Turn")
            .map(|(index, _)| ancestry_start + index);
        loop {
            let (turn, decision) = (turns.next(), decisions.next());
            if turn.is_none() && decision.is_none() {
                break;
            }
            priority.extend(
                turn.into_iter()
                    .chain(decision)
                    .map(|index| (index, CONTEXT_ITEM_LIMIT)),
            );
        }
        priority.extend(
            path.iter()
                .enumerate()
                .rev()
                .filter(|(index, node)| node.kind == "Task" && Some(*index) != nearest_task)
                .map(|(index, _)| (ancestry_start + index, 1024)),
        );

        let mut retain = vec![false; sources.len()];
        let mut budget = CONTEXT_LIMIT - CONTEXT_NOTICE_BYTES;
        const TRUNCATED: &str = "\n[PiNode：已截断此来源的文本。]\n";
        for (index, item_limit) in priority {
            let text = &mut sources[index].text;
            let limit = item_limit.min(budget);
            if text.len() > limit {
                if limit < CONTEXT_NOTICE_BYTES {
                    continue;
                }
                let mut end = limit - TRUNCATED.len();
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                text.push_str(TRUNCATED);
            }
            budget -= text.len();
            retain[index] = true;
        }
        let omitted = retain.iter().filter(|included| !**included).count();
        let mut sources: Vec<ContextSource> = sources
            .into_iter()
            .zip(retain)
            .filter_map(|(source, included)| included.then_some(source))
            .collect();
        if omitted > 0 {
            sources.push(ContextSource {
                kind: ContextSourceKind::BudgetNotice,
                node_id: path.last().unwrap().id,
                title: "上下文限制".into(),
                text: format!("[PiNode：为限制上下文长度，已省略 {omitted} 条来源。]\n"),
            });
        }
        sources
    }

    #[cfg(test)]
    pub fn context(nodes: &[Node], parent: i64) -> Result<String> {
        let path = Self::lineage(nodes, parent)?;
        Ok(Self::context_sources(nodes, &path)?
            .into_iter()
            .map(|source| source.text)
            .collect())
    }

    pub fn turn_context(&self, id: i64) -> Result<TurnContext> {
        let input = self.db.query_row(
            "SELECT context FROM nodes WHERE id=? AND kind='Turn'",
            [id],
            |row| row.get(0),
        )?;
        let mut statement = self.db.prepare(
            "SELECT kind,node_id,title,text FROM turn_context_sources
             WHERE turn_id=? ORDER BY source_order",
        )?;
        let mut rows = statement.query([id])?;
        let mut sources = Vec::new();
        while let Some(row) = rows.next()? {
            sources.push(ContextSource {
                kind: ContextSourceKind::parse(row.get_ref(0)?.as_str()?)?,
                node_id: row.get(1)?,
                title: row.get(2)?,
                text: row.get(3)?,
            });
        }
        Ok(TurnContext {
            input,
            sources: (!sources.is_empty()).then_some(sources),
        })
    }

    pub fn save_decision(&self, id: i64, text: &str, scope: DecisionScope) -> Result<()> {
        let count = self.db.execute(
            "UPDATE nodes SET decision=?, decision_scope=? WHERE id=?
             AND ((kind='Module' AND ?2='module') OR (kind='Turn' AND status='已完成'))",
            params![text.trim(), scope.as_str(), id],
        )?;
        ensure!(count == 1, "请在模块或成功节点中保存结论");
        Ok(())
    }

    pub fn start(&self, parent: &Node, prompt: &str, route: &str) -> Result<(i64, String, String)> {
        let transaction = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let nodes = Self::read_nodes(&transaction)?;
        let path = Self::lineage(&nodes, parent.id)?;
        let parent = path.last().context("节点不存在")?;
        ensure!(
            parent.kind == "Turn" || parent.kind == "Task",
            "请在叶子任务中执行"
        );
        ensure!(
            !nodes
                .iter()
                .any(|n| n.parent == Some(parent.id) && n.kind == "Task"),
            "请在最底层任务中执行"
        );
        let base = if parent.kind == "Turn" {
            ensure!(parent.status == "已完成", "请从成功节点或其上级重试");
            &parent.snapshot
        } else {
            &parent.base
        };
        let sources = Self::context_sources(&nodes, &path)?;
        let context: String = sources.iter().map(|source| source.text.as_str()).collect();
        let input = format!("工程上下文\n{context}\n本轮要求\n{prompt}");
        let task = path
            .iter()
            .rfind(|node| node.kind == "Task")
            .context("缺少任务节点")?;
        let mut members = std::collections::HashSet::from([task.id]);
        let x = if parent.kind == "Turn" {
            parent.x + 210.
        } else {
            32.
        };
        let mut y = if parent.kind == "Turn" { parent.y } else { 56. };
        let mut occupied = Vec::new();
        for node in nodes.iter().filter(|n| n.kind == "Turn") {
            if node.parent.is_some_and(|p| members.contains(&p)) {
                members.insert(node.id);
                if (node.x - x).abs() < 195. {
                    occupied.push(node.y);
                }
            }
        }
        while occupied.iter().any(|row| (row - y).abs() < 90.) {
            y += 98.;
        }
        let id = Self::insert(
            &transaction,
            Some(parent.id),
            "Turn",
            prompt,
            base,
            route,
            &input,
        )?;
        transaction.execute(
            "UPDATE nodes SET x=?, y=?, turn_owner=? WHERE id=?",
            params![x, y, self.session.owner_name(), id],
        )?;
        {
            let mut statement = transaction.prepare(
                "INSERT INTO turn_context_sources(turn_id,source_order,kind,node_id,title,text)
                 VALUES(?,?,?,?,?,?)",
            )?;
            for (order, source) in sources.iter().enumerate() {
                statement.execute(params![
                    id,
                    order,
                    source.kind.as_str(),
                    source.node_id,
                    source.title,
                    source.text,
                ])?;
            }
        }
        transaction.commit()?;
        Ok((id, base.clone(), input))
    }
    pub fn position(&self, id: i64, x: f32, y: f32) -> Result<()> {
        // Keep subpixel precision for the f32 layout and wire tessellation.
        ensure!(
            x.abs() <= 1_000_000. && y.abs() <= 1_000_000.,
            "坐标必须在 ±1,000,000 以内"
        );
        let count = self.db.execute(
            "UPDATE nodes SET x=?,y=? WHERE id=? AND kind='Module'",
            params![x, y, id],
        )?;
        ensure!(count == 1, "找不到模块 #{id}");
        Ok(())
    }
    pub fn set_dependency(&self, src: i64, dst: i64, linked: bool) -> Result<bool> {
        ensure!(src != dst, "模块不能依赖自身");
        let count: usize = self.db.query_row(
            "SELECT count(*) FROM nodes WHERE id IN (?,?) AND kind='Module'",
            params![src, dst],
            |row| row.get(0),
        )?;
        ensure!(count == 2, "依赖两端都必须是已有模块");
        let sql = if linked {
            "INSERT OR IGNORE INTO links(src,dst) VALUES(?,?)"
        } else {
            "DELETE FROM links WHERE src=? AND dst=?"
        };
        Ok(self.db.execute(sql, params![src, dst])? != 0)
    }
    pub fn finish(&self, id: i64, result: Result<(String, String)>) -> Result<()> {
        self.finish_ref(id, &result)
    }

    pub fn finish_ref(&self, id: i64, result: &Result<(String, String)>) -> Result<()> {
        let error;
        let (status, reply, snapshot) = match result {
            Ok((reply, snapshot)) => ("已完成", reply.as_str(), snapshot.as_str()),
            Err(e) => {
                error = format!("{e:#}");
                ("失败", error.as_str(), "")
            }
        };
        let updated = self.db.execute(
            "UPDATE nodes SET status=?,reply=?,snapshot=?,turn_owner=NULL WHERE id=?
             AND kind='Turn' AND (status='待保存' OR (status='运行中' AND turn_owner=?))",
            params![status, reply, snapshot, id, self.session.owner_name()],
        )?;
        ensure!(updated == 1, "此轮当前无法保存结果");
        Ok(())
    }

    pub fn await_manual_snapshot(&self, id: i64) -> Result<()> {
        let updated = self.db.execute(
            "UPDATE nodes SET status='待保存',turn_owner=NULL WHERE id=?
             AND kind='Turn' AND status='运行中' AND turn_owner=?",
            params![id, self.session.owner_name()],
        )?;
        ensure!(updated == 1, "此轮当前无法等待手动保存");
        Ok(())
    }
}

pub fn create_worktree(repo: &Path, dir: &Path, base: &str) -> Result<()> {
    fs::create_dir_all(dir.parent().context("无工作目录")?)?;
    git(
        repo,
        &[
            "worktree",
            "add",
            "--detach",
            dir.to_str().context("路径编码错误")?,
            base,
        ],
    )?;
    Ok(())
}
pub fn snapshot(dir: &Path) -> Result<String> {
    git(dir, &["add", "-A"])?;
    git(
        dir,
        &[
            "-c",
            "user.name=PiNode",
            "-c",
            "user.email=pinode@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "PiNode turn snapshot",
        ],
    )?;
    git(dir, &["rev-parse", "HEAD"])
}
pub fn demo() -> Result<PathBuf> {
    let data = data_dir()?;
    fs::create_dir_all(&data)?;
    let setup = Project::open_lock(&data.join("demo.lock"))?;
    FileExt::lock_exclusive(&setup)?;
    let dir = data.join("demo-game");
    if dir.join(".git").exists() {
        return Ok(dir);
    }
    fs::create_dir_all(&dir)?;
    if fs::read_dir(&dir)?.next().is_some() {
        bail!("演示工程目录已存在文件，请选择自己的 Git 工程")
    }
    fs::create_dir_all(dir.join("src"))?;
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname=\"combat-demo\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
    )?;
    fs::write(dir.join(".gitignore"), "/target/\n")?;
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn hit_stop_frames(heavy: bool) -> u32 { if heavy { 4 } else { 1 } }\n\n#[test]\nfn heavy_hit_lasts_longer() { assert!(hit_stop_frames(true) > hit_stop_frames(false)); }\n",
    )?;
    git(&dir, &["init"])?;
    snapshot(&dir)?;
    Ok(dir)
}
