//! Conversations and their messages: identity, storage, and the upgrade from
//! histories that were keyed by their scope alone.
//!
//! The schema only ever grows, so an older Weft still reads and writes the same
//! file. What it writes has no conversation and is adopted on the next open.

use super::{
    process::{self, Activity},
    store::{Store, acquire, decode, text_enum},
};
use crate::view_control::lock_is_held;
use anyhow::{Context, Result, ensure};
use rusqlite::{
    OptionalExtension, Row, ToSql, Transaction, TransactionBehavior, params,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// What a conversation is about. It never changes once the conversation exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "lowercase", deny_unknown_fields)]
pub enum Scope {
    Architect {
        project: PathBuf,
    },
    Node {
        project: PathBuf,
        workflow: PathBuf,
        run_id: Option<i64>,
        node_id: String,
    },
}

impl Scope {
    pub fn project(&self) -> &PathBuf {
        match self {
            Self::Architect { project } | Self::Node { project, .. } => project,
        }
    }

    /// The values stored for this scope.
    fn key(&self) -> Result<Key> {
        let absolute = |path: &PathBuf| -> Result<String> {
            ensure!(!path.as_os_str().is_empty(), "对话路径不能为空");
            Ok(std::path::absolute(path)?
                .to_str()
                .context("对话路径编码错误")?
                .to_owned())
        };
        Ok(match self {
            Self::Architect { project } => Key {
                scope: "architect".into(),
                project: absolute(project)?,
                workflow: None,
                run_id: None,
                node_id: None,
            },
            Self::Node {
                project,
                workflow,
                run_id,
                node_id,
            } => {
                ensure!(!node_id.trim().is_empty(), "缺少节点 ID");
                Key {
                    scope: "node".into(),
                    project: absolute(project)?,
                    workflow: Some(absolute(workflow)?),
                    run_id: *run_id,
                    node_id: Some(node_id.clone()),
                }
            }
        })
    }
}

/// The five scope columns, as both tables hold them.
struct Key {
    scope: String,
    project: String,
    workflow: Option<String>,
    run_id: Option<i64>,
    node_id: Option<String>,
}

impl Key {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self {
            scope: r.get("scope")?,
            project: r.get("project")?,
            workflow: r.get("workflow")?,
            run_id: r.get("run_id")?,
            node_id: r.get("node_id")?,
        })
    }

    fn params(&self) -> [&dyn ToSql; 5] {
        [
            &self.scope,
            &self.project,
            &self.workflow,
            &self.run_id,
            &self.node_id,
        ]
    }

    fn into_scope(self) -> Scope {
        let project = PathBuf::from(self.project);
        if self.scope == "architect" {
            Scope::Architect { project }
        } else {
            Scope::Node {
                project,
                workflow: self.workflow.unwrap_or_default().into(),
                run_id: self.run_id,
                node_id: self.node_id.unwrap_or_default(),
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Conversation {
    pub id: i64,
    #[serde(flatten)]
    pub scope: Scope,
    pub title: String,
    /// Empty until the user picks one, which means following the default.
    pub model: String,
    /// Likewise.
    pub effort: String,
    /// Likewise; `follow` is a picked choice, unlike empty.
    pub service_tier: String,
    pub updated: String,
    pub age_seconds: u64,
    /// A reply is being written, by this process or another.
    pub busy: bool,
}

text_enum!(Speaker { User="user", Assistant="assistant" });

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub role: Speaker,
    pub content: String,
    pub proposal_json: Option<Value>,
}

#[derive(Serialize)]
pub struct SavedMessage {
    pub id: i64,
    #[serde(flatten)]
    pub message: Message,
    pub created: String,
    /// On what the user said: what the model did about it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub process: Vec<Activity>,
    /// The user stopped the reply to this.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL, project TEXT NOT NULL, workflow TEXT,
  run_id INTEGER REFERENCES runs(id), node_id TEXT, role TEXT NOT NULL, content TEXT NOT NULL,
  proposal_json TEXT, created TEXT NOT NULL DEFAULT (datetime('now','localtime')));
CREATE TABLE IF NOT EXISTS chat_proposals(message INTEGER PRIMARY KEY REFERENCES messages(id));
CREATE TABLE IF NOT EXISTS conversations(
  id INTEGER PRIMARY KEY, scope TEXT NOT NULL, project TEXT NOT NULL, workflow TEXT,
  run_id INTEGER REFERENCES runs(id), node_id TEXT,
  title TEXT NOT NULL DEFAULT '', model TEXT NOT NULL DEFAULT '', effort TEXT NOT NULL DEFAULT '',
  service_tier TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL DEFAULT (datetime('now','localtime')),
  updated TEXT NOT NULL DEFAULT (strftime('%Y-%m-%d %H:%M:%f','now','localtime')),
  deleted TEXT);
CREATE TABLE IF NOT EXISTS turn_events(
  id INTEGER PRIMARY KEY, message INTEGER NOT NULL REFERENCES messages(id),
  kind TEXT NOT NULL, payload TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS turn_event_message ON turn_events(message,id);
";

/// The event of a turn that the user stopped.
pub(super) const STOPPED: &str = "stopped";

/// Matches the five scope columns, bound in the order of `Key::params`.
const SAME_SCOPE: &str =
    "scope=?1 AND project=?2 AND workflow IS ?3 AND run_id IS ?4 AND node_id IS ?5";

const LIVE: &str =
    "SELECT *, max(0, unixepoch('now','localtime') - unixepoch(updated)) AS age_seconds,
    (SELECT content FROM messages WHERE scope='node' AND conversation=conversations.id
     AND role='user' ORDER BY id LIMIT 1) AS opening
    FROM conversations WHERE deleted IS NULL";

const TITLE_CHARS: usize = 40;

/// The title a conversation takes from its first message.
fn title_from(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    line.chars().take(TITLE_CHARS).collect()
}

impl Store {
    pub(super) fn open_conversations(&self) -> Result<()> {
        self.db.execute_batch(SCHEMA)?;
        // Look before writing: a running process must not have to give up
        // its write lock just because another one opens the database.
        if self.linked()? && self.tiered()? && !self.has_orphans()? {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        // Another process may have done it while this one waited.
        if !self.linked()? {
            self.db.execute_batch(
                "ALTER TABLE messages ADD COLUMN conversation INTEGER REFERENCES conversations(id);
                 CREATE INDEX IF NOT EXISTS message_conversation ON messages(conversation,id);",
            )?;
        }
        if !self.tiered()? {
            self.db.execute_batch(
                "ALTER TABLE conversations ADD COLUMN service_tier TEXT NOT NULL DEFAULT ''",
            )?;
        }
        self.adopt()?;
        tx.commit()?;
        Ok(())
    }

    fn linked(&self) -> Result<bool> {
        self.has_column("messages", "conversation")
    }

    fn tiered(&self) -> Result<bool> {
        self.has_column("conversations", "service_tier")
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2)",
            [table, column],
            |r| r.get(0),
        )?)
    }

    fn has_orphans(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation IS NULL)",
            [],
            |r| r.get(0),
        )?)
    }

    /// Gives messages without a conversation the latest one of their scope.
    fn adopt(&self) -> Result<()> {
        let keys = self.query(
            "SELECT DISTINCT scope,project,workflow,run_id,node_id FROM messages
             WHERE conversation IS NULL ORDER BY id",
            [],
            Key::from_row,
        )?;
        for key in keys {
            let id = match self.latest_of(&key)? {
                Some(id) => id,
                None => {
                    let id = self.insert_conversation(&key, "", "", "", "")?;
                    let first: Option<String> = self
                        .db
                        .query_row(
                            &format!(
                                "SELECT content FROM messages WHERE {SAME_SCOPE}
                                 AND conversation IS NULL AND role='user' ORDER BY id LIMIT 1"
                            ),
                            &key.params()[..],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(first) = first {
                        self.entitle(id, &first)?;
                    }
                    // Its age is that of the history, not of this upgrade.
                    self.db.execute(
                        &format!(
                            "UPDATE conversations SET (created,updated)=
                             (SELECT min(created),max(created) FROM messages
                              WHERE {SAME_SCOPE} AND conversation IS NULL)
                             WHERE id=?6"
                        ),
                        &[&key.params()[..], &[&id]].concat()[..],
                    )?;
                    id
                }
            };
            self.db.execute(
                &format!(
                    "UPDATE conversations SET updated=max(updated,
                     (SELECT coalesce(max(created),'') FROM messages
                      WHERE {SAME_SCOPE} AND conversation IS NULL))
                     WHERE id=?6"
                ),
                &[&key.params()[..], &[&id]].concat()[..],
            )?;
            self.db.execute(
                &format!(
                    "UPDATE messages SET conversation=?6 WHERE {SAME_SCOPE} AND conversation IS NULL"
                ),
                &[&key.params()[..], &[&id]].concat()[..],
            )?;
        }
        Ok(())
    }

    fn insert_conversation(
        &self,
        key: &Key,
        title: &str,
        model: &str,
        effort: &str,
        service_tier: &str,
    ) -> Result<i64> {
        self.db.execute(
            "INSERT INTO conversations(scope,project,workflow,run_id,node_id,title,model,effort,service_tier)
             VALUES(?,?,?,?,?,?,?,?,?)",
            &[&key.params()[..], &[&title, &model, &effort, &service_tier]].concat()[..],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn create_conversation(
        &self,
        scope: &Scope,
        title: &str,
        model: &str,
        effort: &str,
        service_tier: &str,
    ) -> Result<i64> {
        self.insert_conversation(&scope.key()?, title.trim(), model, effort, service_tier)
    }

    fn conversation_row(&self, r: &Row) -> rusqlite::Result<Conversation> {
        let id = r.get("id")?;
        let mut title: String = r.get("title")?;
        // A node conversation goes by its node unless the user named it. Older
        // versions saved its first message as the title.
        if r.get::<_, Option<String>>("opening")?
            .is_some_and(|text| title_from(&text) == title)
        {
            title.clear();
        }
        Ok(Conversation {
            id,
            scope: Key::from_row(r)?.into_scope(),
            title,
            model: r.get("model")?,
            effort: r.get("effort")?,
            service_tier: r.get("service_tier")?,
            updated: r.get("updated")?,
            age_seconds: r.get("age_seconds")?,
            busy: lock_is_held(&self.turn_lock(id)).unwrap_or(false),
        })
    }

    pub fn conversation(&self, id: i64) -> Result<Conversation> {
        self.db
            .query_row(&format!("{LIVE} AND id=?"), [id], |r| {
                self.conversation_row(r)
            })
            .optional()?
            .with_context(|| format!("没有对话 #{id}"))
    }

    /// Most recently used first, for one project or all of them.
    pub fn conversations(&self, project: Option<&std::path::Path>) -> Result<Vec<Conversation>> {
        let project = project
            .map(|path| {
                Scope::Architect {
                    project: path.into(),
                }
                .key()
            })
            .transpose()?
            .map(|key| key.project);
        self.query(
            &format!("{LIVE} AND (?1 IS NULL OR project=?1) ORDER BY updated DESC, id DESC"),
            [project],
            |r| self.conversation_row(r),
        )
    }

    fn latest_of(&self, key: &Key) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row(
                &format!(
                    "SELECT id FROM conversations WHERE deleted IS NULL AND {SAME_SCOPE}
                     ORDER BY updated DESC, id DESC LIMIT 1"
                ),
                &key.params()[..],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The conversation the scope continues in when none is named.
    pub fn latest_conversation(&self, scope: &Scope) -> Result<Option<i64>> {
        self.latest_of(&scope.key()?)
    }

    fn update_conversation(&self, sql: &str, params: impl rusqlite::Params) -> Result<()> {
        ensure!(self.db.execute(sql, params)? == 1, "没有这个对话");
        Ok(())
    }

    pub fn rename_conversation(&self, id: i64, title: &str) -> Result<()> {
        ensure!(!title.trim().is_empty(), "对话标题不能为空");
        self.update_conversation(
            "UPDATE conversations SET title=? WHERE id=? AND deleted IS NULL",
            params![title.trim(), id],
        )
    }

    /// Moves a source definition's node conversations to the node's new name.
    /// Those of a run stay with its snapshot, where the node keeps the old one.
    pub fn rename_node_conversations(&self, workflow: &Path, old: &str, new: &str) -> Result<()> {
        // Compare resolved paths: a folder can be spelled in more than one way.
        let folder = workflow.canonicalize()?;
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        for table in ["conversations", "messages"] {
            let rows = format!("FROM {table} WHERE scope='node' AND run_id IS NULL AND node_id=?");
            let stored = self.query(&format!("SELECT DISTINCT workflow {rows}"), [old], |r| {
                r.get::<_, String>(0)
            })?;
            for path in stored {
                if Path::new(&path).canonicalize().is_ok_and(|p| p == folder) {
                    self.db.execute(
                        &format!(
                            "UPDATE {table} SET node_id=?1
                             WHERE scope='node' AND run_id IS NULL AND node_id=?2 AND workflow=?3"
                        ),
                        params![new, old, path],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Names an untitled conversation after its first message. One about a
    /// node stays untitled, which means the node's title.
    pub fn entitle(&self, id: i64, text: &str) -> Result<()> {
        self.db.execute(
            "UPDATE conversations SET title=? WHERE id=? AND title='' AND scope<>'node'",
            params![title_from(text), id],
        )?;
        Ok(())
    }

    /// Removes it from every list. The rows stay: message numbers are what
    /// `flow apply` names, and SQLite would hand a deleted one out again.
    pub fn delete_conversation(&self, id: i64) -> Result<()> {
        self.update_conversation(
            "UPDATE conversations SET deleted=datetime('now','localtime')
             WHERE id=? AND deleted IS NULL",
            [id],
        )
    }

    fn turn_lock(&self, id: i64) -> PathBuf {
        self.lock.with_file_name("chats").join(format!("{id}.lock"))
    }

    /// Held while a reply is written, so a conversation takes one at a time.
    pub fn reserve_turn(&self, id: i64) -> Result<File> {
        let path = self.turn_lock(id);
        fs::create_dir_all(path.parent().context("无对话锁目录")?)?;
        // Someone listing conversations holds it for a moment.
        let lock = acquire(&path, Duration::from_millis(500), "这个对话正在回复")?;
        // A request left from an earlier reply is not one to stop this.
        let _ = fs::remove_file(self.turn_stop(id));
        Ok(lock)
    }

    /// Its presence asks the process writing the reply to stop.
    fn turn_stop(&self, id: i64) -> PathBuf {
        self.turn_lock(id).with_extension("stop")
    }

    /// Asks for the reply being written to stop, if one is.
    pub fn request_turn_stop(&self, id: i64) -> Result<bool> {
        let replying = lock_is_held(&self.turn_lock(id)).unwrap_or(false);
        if replying {
            fs::write(self.turn_stop(id), "")?;
        }
        Ok(replying)
    }

    /// Sets `cancel` once someone asks for the reply to stop. Ends by itself
    /// when nothing else holds `cancel`.
    pub fn watch_turn_stop(&self, id: i64, cancel: &Arc<AtomicBool>) {
        let file = self.turn_stop(id);
        let cancel = Arc::downgrade(cancel);
        thread::spawn(move || {
            while let Some(cancel) = cancel.upgrade() {
                if file.exists() {
                    cancel.store(true, Ordering::Relaxed);
                    break;
                }
                drop(cancel);
                thread::sleep(Duration::from_millis(150));
            }
        });
    }

    pub fn append_message(&self, conversation: i64, message: &Message) -> Result<i64> {
        let added = self.db.execute(
            "INSERT INTO messages(conversation,scope,project,workflow,run_id,node_id,role,content,proposal_json)
             SELECT id,scope,project,workflow,run_id,node_id,?,?,? FROM conversations
             WHERE id=? AND deleted IS NULL",
            params![
                message.role,
                message.content,
                message.proposal_json.as_ref().map(Value::to_string),
                conversation
            ],
        )?;
        ensure!(added == 1, "没有对话 #{conversation}");
        let id = self.db.last_insert_rowid();
        if message.role == Speaker::User {
            self.entitle(conversation, &message.content)?;
        }
        self.db.execute(
            "UPDATE conversations SET updated=strftime('%Y-%m-%d %H:%M:%f','now','localtime')
             WHERE id=?",
            [conversation],
        )?;
        Ok(id)
    }

    pub fn messages(&self, conversation: i64) -> Result<Vec<SavedMessage>> {
        let mut events: HashMap<i64, Vec<(String, Value)>> = HashMap::new();
        for (message, kind, payload) in self.query(
            "SELECT e.message, e.kind, e.payload FROM turn_events e
             JOIN messages m ON m.id=e.message WHERE m.conversation=? ORDER BY e.id",
            [conversation],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    decode::<Value>(r.get(2)?)?,
                ))
            },
        )? {
            events.entry(message).or_default().push((kind, payload));
        }
        let mut messages = self.query(
            "SELECT * FROM messages WHERE conversation=? ORDER BY id",
            [conversation],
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
                    process: Vec::new(),
                    stopped: false,
                })
            },
        )?;
        for i in 0..messages.len() {
            let replied = messages
                .get(i + 1)
                .is_some_and(|next| next.message.role == Speaker::Assistant);
            if let Some(events) = events.get(&messages[i].id) {
                messages[i].stopped = events.iter().any(|(kind, _)| kind == STOPPED);
                messages[i].process = process::activities(events, replied);
            }
        }
        Ok(messages)
    }

    /// Adds to what a turn did about `message`. Text that continues the last
    /// text joins it, so a streamed sentence stays one row.
    pub fn turn_event(&self, message: i64, kind: &str, payload: &Value) -> Result<()> {
        if kind == "text" {
            let joined = self.db.execute(
                "UPDATE turn_events
                 SET payload=json_set(payload,'$.delta',json_extract(payload,'$.delta') || ?2)
                 WHERE id=(SELECT max(id) FROM turn_events WHERE message=?1) AND kind='text'",
                params![message, payload["delta"].as_str().unwrap_or_default()],
            )?;
            if joined == 1 {
                return Ok(());
            }
        }
        self.db.execute(
            "INSERT INTO turn_events(message,kind,payload) VALUES(?,?,?)",
            params![message, kind, payload.to_string()],
        )?;
        Ok(())
    }

    /// Takes back a question whose reply failed.
    pub fn retract(&self, message: i64) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        tx.execute("DELETE FROM turn_events WHERE message=?", [message])?;
        tx.execute("DELETE FROM messages WHERE id=?", [message])?;
        tx.commit()?;
        Ok(())
    }

    fn save_choice(
        &self,
        conversation: i64,
        (model, effort, service_tier): (&str, &str, &str),
    ) -> Result<()> {
        self.db.execute(
            "UPDATE conversations SET model=?, effort=?, service_tier=? WHERE id=?",
            params![model, effort, service_tier, conversation],
        )?;
        Ok(())
    }

    /// Marks the reply to `message` as stopped, keeping the choice it was
    /// asked with.
    pub fn save_stopped(
        &self,
        conversation: i64,
        message: i64,
        choice: (&str, &str, &str),
    ) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        self.turn_event(message, STOPPED, &Value::Null)?;
        self.save_choice(conversation, choice)?;
        tx.commit()?;
        Ok(())
    }

    /// Saves the answer to the message `asked` and the choice it was answered
    /// with.
    pub fn save_turn(
        &self,
        conversation: i64,
        asked: i64,
        assistant: &Message,
        choice: (&str, &str, &str),
    ) -> Result<i64> {
        // Immediate: it reads before it writes, while others may be writing.
        let tx = Transaction::new_unchecked(&self.db, TransactionBehavior::Immediate)?;
        let rows = self.messages(conversation)?;
        ensure!(
            rows.last().map(|m| m.id) == Some(asked),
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
        let id = self.append_message(conversation, assistant)?;
        if assistant.proposal_json.is_some() {
            tx.execute("INSERT INTO chat_proposals(message) VALUES(?)", [id])?;
        }
        self.save_choice(conversation, choice)?;
        tx.commit()?;
        Ok(id)
    }

    /// Only validated assistant turns qualify. The generic history importer
    /// cannot create executable proposals.
    pub fn proposal(&self, id: i64) -> Result<(Scope, Value)> {
        let (key, proposal, deleted) = self
            .db
            .query_row(
                "SELECT c.*, m.proposal_json, c.deleted IS NOT NULL AS gone FROM messages m
                 JOIN chat_proposals p ON p.message=m.id
                 JOIN conversations c ON c.id=m.conversation WHERE m.id=?",
                [id],
                |r| {
                    Ok((
                        Key::from_row(r)?,
                        decode(r.get("proposal_json")?)?,
                        r.get::<_, bool>("gone")?,
                    ))
                },
            )
            .optional()?
            .context("找不到已验证的提案")?;
        ensure!(!deleted, "提案所在的对话已删除");
        Ok((key.into_scope(), proposal))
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
        ensure!(changed == 1, "提案已处理或已被替换");
        Ok(())
    }
}
