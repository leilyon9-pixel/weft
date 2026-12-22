//! Reusable team role definitions stored under `<repo>/roles/<id>/`.
//!
//! A role captures stable responsibilities, abstract input/knowledge slots,
//! output contracts and work instructions. Workflows bind concrete upstream
//! outputs and project files to a pinned `<id>@<version>` reference.

use super::definition::{Give, Node, Workflow};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const ROLE_FORMAT: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub about: String,
    #[serde(default = "default_true")]
    pub required: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub format: u32,
    pub id: String,
    pub version: String,
    pub title: String,
    #[serde(default)]
    pub maintainer: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, Slot>,
    #[serde(default)]
    pub knowledge: BTreeMap<String, Slot>,
    #[serde(default)]
    pub gives: BTreeMap<String, Give>,
    #[serde(default)]
    pub pass: BTreeMap<String, String>,
    #[serde(default)]
    pub writes: bool,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(skip)]
    pub body: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RoleUsage {
    pub workflow: String,
    pub path: PathBuf,
    pub node: String,
    pub version: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RoleEntry {
    pub id: String,
    pub version: String,
    pub archived_versions: Vec<String>,
    pub title: String,
    pub maintainer: String,
    pub summary: String,
    pub path: PathBuf,
    pub used_by: Vec<RoleUsage>,
}

/// Splits `"role-id@1.0.0"` into `("role-id", "1.0.0")`.
pub fn parse_ref(spec: &str) -> Result<(&str, &str)> {
    let (id, version) = spec
        .split_once('@')
        .with_context(|| format!("角色引用 {spec} 须写成 角色ID@版本号"))?;
    ensure!(valid_role_id(id), "角色 ID {id} 只能用字母、数字、- 和 _");
    ensure!(
        !version.trim().is_empty()
            && !version.contains(['/', '\\', ' '])
            && !version.contains(".."),
        "角色版本号 {version} 无效"
    );
    Ok((id, version))
}

fn valid_version(version: &str) -> bool {
    !version.trim().is_empty()
        && !version.contains(['/', '\\', ' '])
        && !version.contains("..")
}

fn valid_role_id(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Locates the `roles/` directory starting from a workflow directory or project root.
pub fn find_roles_dir(start: &Path) -> Option<PathBuf> {
    let mut current = std::path::absolute(start).ok()?;
    for _ in 0..5 {
        let candidate = current.join("roles");
        if candidate.is_dir() {
            return Some(candidate);
        }
        if !current.pop() {
            break;
        }
    }
    None
}

impl Role {
    /// Creates a minimal valid starter template for a new shared role.
    pub fn template(id: &str, title: &str, body: &str) -> Self {
        let mut inputs = BTreeMap::new();
        inputs.insert(
            "requirement".into(),
            Slot {
                about: "本次任务的输入要求".into(),
                required: true,
            },
        );
        let mut gives = BTreeMap::new();
        gives.insert("result".into(), Give::Text("本节点产出的主要结果".into()));
        Self {
            format: ROLE_FORMAT,
            id: id.to_owned(),
            version: "1.0.0".into(),
            title: title.to_owned(),
            maintainer: String::new(),
            summary: String::new(),
            inputs,
            knowledge: BTreeMap::new(),
            gives,
            pass: BTreeMap::new(),
            writes: false,
            commands: Vec::new(),
            body: body.to_owned(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.format == ROLE_FORMAT,
            "不支持的角色格式版本 {}",
            self.format
        );
        ensure!(
            valid_role_id(&self.id),
            "角色 ID {} 只能用字母、数字、- 和 _",
            self.id
        );
        ensure!(
            valid_version(&self.version),
            "角色版本号 {} 无效",
            self.version
        );
        ensure!(!self.title.trim().is_empty(), "角色名称不能为空");
        ensure!(!self.body.trim().is_empty(), "角色提示词正文不能为空");
        ensure!(!self.gives.is_empty(), "共享节点至少需要声明一个产出字段");
        for key in self
            .inputs
            .keys()
            .chain(self.knowledge.keys())
            .chain(self.gives.keys())
        {
            ensure!(
                valid_role_id(key),
                "槽位或产出名 {key} 只能用字母、数字、- 和 _"
            );
        }
        for (name, give) in &self.gives {
            if let Give::Choice { choices, .. } = give {
                ensure!(!choices.is_empty(), "产出 {name} 的枚举选项不能为空");
            }
        }
        for (name, want) in &self.pass {
            let Some(give) = self.gives.get(name) else {
                bail!("通过条件引用了未声明的产出 {name}");
            };
            if let Give::Choice { choices, .. } = give {
                ensure!(
                    choices.contains(want),
                    "通过条件 {name}={want} 不在选项 [{}] 中",
                    choices.join("、")
                );
            }
        }
        Ok(())
    }

    /// Loads the current version of `<project>/roles/<id>/`.
    pub fn load_current(project: &Path, id: &str) -> Result<Self> {
        ensure!(valid_role_id(id), "角色 ID {id} 无效");
        let dir = project.join("roles").join(id);
        ensure!(dir.is_dir(), "找不到共享角色 {id}");
        let role = Self::read_dir(&dir)?;
        ensure!(role.id == id, "角色目录 {id} 与声明 ID {} 不一致", role.id);
        Ok(role)
    }

    /// Loads either `id` (current) or `id@version` (current or archived).
    pub fn load_spec(project: &Path, spec: &str) -> Result<Self> {
        if let Ok((id, version)) = parse_ref(spec) {
            Self::load_version(&project.join("roles"), id, version)
        } else {
            Self::load_current(project, spec)
        }
    }

    /// Creates a brand new shared role under `<project>/roles/<id>/`.
    pub fn create(project: &Path, role: Self) -> Result<PathBuf> {
        role.validate()?;
        let roles_dir = project.join("roles");
        ensure!(
            !roles_dir.join(&role.id).exists(),
            "共享角色 {} 已存在，请直接编辑或发布新版本",
            role.id
        );
        role.save(&roles_dir)
    }

    /// Updates the current version of an existing shared role in place.
    pub fn save_in_place(&self, project: &Path) -> Result<PathBuf> {
        self.validate()?;
        let roles_dir = project.join("roles");
        let dir = roles_dir.join(&self.id);
        ensure!(dir.is_dir(), "找不到共享角色 {}", self.id);
        let existing = Self::read_dir(&dir)?;
        ensure!(
            existing.version == self.version,
            "原地保存不能直接改版本号（当前 {}，传入 {}），请使用发布新版本",
            existing.version,
            self.version
        );
        self.save(&roles_dir)
    }

    /// Archives the current version into `versions/<old>/` and publishes `new_version`.
    /// Existing workflows pinned to `<id>@<old>` continue resolving without breakage.
    pub fn publish_new_version(
        &mut self,
        project: &Path,
        new_version: &str,
    ) -> Result<PathBuf> {
        ensure!(valid_version(new_version), "新版本号 {new_version} 无效");
        let roles_dir = project.join("roles");
        let dir = roles_dir.join(&self.id);
        ensure!(dir.is_dir(), "找不到共享角色 {}", self.id);
        let current = Self::read_dir(&dir)?;
        ensure!(
            current.version != new_version,
            "新版本号 {new_version} 与当前版本相同"
        );
        let archive_dir = dir.join("versions").join(&current.version);
        let new_archive_check = dir.join("versions").join(new_version);
        ensure!(
            !new_archive_check.exists(),
            "版本 {new_version} 已在归档历史中，请使用新的版本号"
        );
        self.version = new_version.to_owned();
        self.validate()?;
        if !archive_dir.exists() {
            fs::create_dir_all(&archive_dir)?;
            fs::write(
                archive_dir.join("role.json"),
                serde_json::to_string_pretty(&current)?,
            )?;
            fs::write(archive_dir.join("role.md"), &current.body)?;
        }
        self.save(&roles_dir)
    }

    /// Loads a specific version of a role from `<roles_dir>/<id>/`.
    pub fn load_version(roles_dir: &Path, id: &str, version: &str) -> Result<Self> {
        let root = roles_dir.join(id);
        ensure!(root.is_dir(), "找不到角色目录 {}", root.display());
        let current = Self::read_dir(&root)?;
        ensure!(
            current.id == id,
            "角色目录名 {} 与 role.json 中的 id {} 不一致",
            id,
            current.id
        );
        if current.version == version {
            return Ok(current);
        }
        let archived = root.join("versions").join(version);
        if archived.is_dir() {
            let role = Self::read_dir(&archived)?;
            ensure!(
                role.id == id && role.version == version,
                "归档角色 {} 与声明的 {}@{} 不一致",
                archived.display(),
                id,
                version
            );
            return Ok(role);
        }
        bail!(
            "角色 {id} 当前版本为 {}，找不到请求的版本 {version}",
            current.version
        );
    }

    pub fn read_dir(dir: &Path) -> Result<Self> {
        let manifest = dir.join("role.json");
        let mut role: Role = serde_json::from_slice(
            &fs::read(&manifest).with_context(|| format!("无法读取角色定义 {}", manifest.display()))?,
        )
        .with_context(|| format!("角色定义 {} 格式有误", manifest.display()))?;
        ensure!(
            role.format == ROLE_FORMAT,
            "不支持的角色格式版本 {}",
            role.format
        );
        ensure!(valid_role_id(&role.id), "角色 ID {} 无效", role.id);
        ensure!(!role.version.trim().is_empty(), "角色 {} 缺少版本号", role.id);
        ensure!(!role.title.trim().is_empty(), "角色 {} 缺少名称", role.id);
        let body_path = dir.join("role.md");
        role.body = fs::read_to_string(&body_path)
            .with_context(|| format!("缺少角色正文 {}", body_path.display()))?;
        ensure!(!role.body.trim().is_empty(), "角色正文 {} 是空的", body_path.display());
        Ok(role)
    }

    pub fn save(&self, roles_dir: &Path) -> Result<PathBuf> {
        ensure!(valid_role_id(&self.id), "角色 ID {} 无效", self.id);
        let dir = roles_dir.join(&self.id);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("role.json"), serde_json::to_string_pretty(self)?)?;
        fs::write(dir.join("role.md"), &self.body)?;
        Ok(dir)
    }
}

/// Discovers all shared roles in `<project>/roles/` and cross-references which
/// workflows under `<project>/workflows/` use each role.
pub fn discover_roles(project: &Path) -> Result<Vec<RoleEntry>> {
    let roles_dir = project.join("roles");
    if !roles_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut usages: BTreeMap<String, Vec<RoleUsage>> = BTreeMap::new();
    for entry in super::definition::discover(project)? {
        if entry.error.is_some() {
            continue;
        }
        if let Ok(workflow) = Workflow::load(&entry.path) {
            for node in &workflow.nodes {
                if let Some(spec) = &node.role
                    && let Ok((role_id, version)) = parse_ref(spec)
                {
                    usages
                        .entry(role_id.to_owned())
                        .or_default()
                        .push(RoleUsage {
                            workflow: workflow.name.clone(),
                            path: entry.path.clone(),
                            node: node.id.clone(),
                            version: version.to_owned(),
                        });
                }
            }
        }
    }

    let mut dirs: Vec<PathBuf> = fs::read_dir(&roles_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("role.json").is_file())
        .collect();
    dirs.sort();

    let mut entries = Vec::new();
    for dir in dirs {
        let role = Role::read_dir(&dir)?;
        let mut archived_versions = Vec::new();
        let versions_dir = dir.join("versions");
        if versions_dir.is_dir() {
            for ver in fs::read_dir(&versions_dir)?.flatten() {
                if ver.path().join("role.json").is_file()
                    && let Some(name) = ver.file_name().to_str()
                {
                    archived_versions.push(name.to_owned());
                }
            }
            archived_versions.sort();
        }
        let used_by = usages.remove(&role.id).unwrap_or_default();
        entries.push(RoleEntry {
            id: role.id,
            version: role.version,
            archived_versions,
            title: role.title,
            maintainer: role.maintainer,
            summary: role.summary,
            path: dir,
            used_by,
        });
    }
    Ok(entries)
}

/// Extracts an embedded Agent node from an existing workflow into a standalone
/// shared role under `<project>/roles/<role_id>/`.
pub fn extract_from_node(
    workflow: &Workflow,
    node: &Node,
    role_id: &str,
    version: &str,
    project: &Path,
) -> Result<(Role, PathBuf)> {
    ensure!(valid_role_id(role_id), "角色 ID {role_id} 无效");
    ensure!(
        node.kind == super::definition::Kind::Agent,
        "只有 Agent 节点可以提取为共享角色"
    );
    let roles_dir = project.join("roles");
    ensure!(
        !roles_dir.join(role_id).exists(),
        "角色 {role_id} 已存在，请直接编辑或升级版本"
    );
    let mut inputs = BTreeMap::new();
    for reference in &node.reads {
        let slot_name = reference
            .rsplit_once('.')
            .map(|(_, out)| out)
            .unwrap_or(reference.as_str());
        let mut key = slot_name.to_owned();
        if inputs.contains_key(&key) {
            key = reference.replace('.', "_");
        }
        inputs.insert(
            key,
            Slot {
                about: format!("由原输入 {reference} 提取"),
                required: true,
            },
        );
    }
    let mut knowledge = BTreeMap::new();
    for (idx, file) in node.files.iter().enumerate() {
        let key = if idx == 0 {
            "guidelines".to_owned()
        } else {
            format!("doc_{}", idx + 1)
        };
        knowledge.insert(
            key,
            Slot {
                about: format!("由原产品文件 {file} 提取"),
                required: true,
            },
        );
    }
    let role = Role {
        format: ROLE_FORMAT,
        id: role_id.to_owned(),
        version: version.to_owned(),
        title: node.title.clone(),
        maintainer: String::new(),
        summary: format!("从工作流「{}」节点 {} 提取", workflow.name, node.id),
        inputs,
        knowledge,
        gives: node.gives.clone(),
        pass: node.pass.clone(),
        writes: node.writes,
        commands: node.commands.clone(),
        body: workflow.instructions(node)?.to_owned(),
    };
    let path = role.save(&roles_dir)?;
    Ok((role, path))
}
