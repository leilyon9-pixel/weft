use super::{ToolSettings, field};
use crate::{
    project::data_dir,
    runner::{Route, external::Invocation},
};
use anyhow::{Context, Result, ensure};
use eframe::egui::{ComboBox, Ui};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs, io::Read, path::Path};

const SETTINGS_NAME: &str = "tool-presets.json";
const SETTINGS_LIMIT: u64 = 1024 * 1024;

#[derive(Default)]
pub(super) struct Editor {
    presets: Option<Vec<Preset>>,
    selection: String,
    name: String,
    include_turn_fields: bool,
    status: String,
    route: Option<Route>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Preset {
    name: String,
    config: Config,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "tool", rename_all = "snake_case")]
enum Config {
    Mcp {
        program: String,
        launch_args: Vec<String>,
        invocation: Option<(String, Value)>,
    },
    Blender {
        program: String,
        paths: Option<(String, String)>,
    },
}

impl Config {
    fn route(&self) -> Route {
        match self {
            Self::Mcp { .. } => Route::Mcp,
            Self::Blender { .. } => Route::Blender,
        }
    }
}

impl ToolSettings {
    pub(super) fn draw_presets(&mut self, ui: &mut Ui, route: Route) {
        ui.collapsing("本机预设", |ui| {
            if self.presets.route != Some(route) {
                self.presets.route = Some(route);
                self.presets.selection.clear();
                self.presets.name.clear();
                self.presets.include_turn_fields = false;
                match data_dir().and_then(|root| read_presets(&root)) {
                    Ok(presets) => {
                        self.presets.presets = Some(presets);
                        self.presets.status.clear();
                    }
                    Err(error) => self.presets.status = format!("读取失败：{error:#}"),
                }
            }
            let mut load = false;
            let mut remove = false;
            ui.horizontal_wrapped(|ui| {
                ComboBox::from_id_salt("local-tool-preset")
                    .selected_text(if self.presets.selection.is_empty() {
                        "选择预设"
                    } else {
                        &self.presets.selection
                    })
                    .show_ui(ui, |ui| {
                        for preset in self
                            .presets
                            .presets
                            .iter()
                            .flatten()
                            .filter(|preset| preset.config.route() == route)
                        {
                            ui.selectable_value(
                                &mut self.presets.selection,
                                preset.name.clone(),
                                &preset.name,
                            );
                        }
                    });
                ui.add_enabled_ui(!self.presets.selection.is_empty(), |ui| {
                    load = ui.small_button("载入").clicked();
                    remove = ui.small_button("移除").clicked();
                });
            });
            if load {
                let selected = self
                    .presets
                    .presets
                    .iter()
                    .flatten()
                    .find(|preset| {
                        preset.name == self.presets.selection && preset.config.route() == route
                    })
                    .cloned();
                if let Some(preset) = selected {
                    self.load_preset(preset);
                }
            }
            if remove {
                let removed = self.presets.selection.clone();
                match data_dir().and_then(|root| {
                    change_presets(&root, |presets| {
                        presets.retain(|preset| {
                            preset.name != removed || preset.config.route() != route
                        });
                    })
                }) {
                    Ok(presets) => {
                        self.presets.presets = Some(presets);
                        self.presets.selection.clear();
                        self.presets.status = format!("已移除 {removed}");
                    }
                    Err(error) => self.presets.status = format!("移除失败：{error:#}"),
                }
            }
            field(
                ui,
                "预设名称",
                &mut self.presets.name,
                "输入名称以保存当前设置",
            );
            let fields = if route == Route::Mcp {
                "同时保存工具名称和参数"
            } else {
                "同时保存场景和导出路径"
            };
            ui.checkbox(&mut self.presets.include_turn_fields, fields);
            if route == Route::Mcp {
                ui.small(
                    "启动参数和选填的工具参数会以明文写入本机。密钥和密码请通过环境变量配置。",
                );
            }
            let name = self.presets.name.trim();
            let exists = self
                .presets
                .presets
                .iter()
                .flatten()
                .any(|preset| preset.name == name && preset.config.route() == route);
            if ui
                .button(if exists {
                    "更新预设"
                } else {
                    "保存预设"
                })
                .clicked()
            {
                match self.save_preset(route) {
                    Ok(()) => self.presets.status = format!("已保存 {}", self.presets.selection),
                    Err(error) => self.presets.status = format!("保存失败：{error:#}"),
                }
            }
            if !self.presets.status.is_empty() {
                ui.small(&self.presets.status);
            }
        });
    }

    fn save_preset(&mut self, route: Route) -> Result<()> {
        let name = self.presets.name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 60,
            "预设名称需为 1 至 60 个字符"
        );
        let config = if route == Route::Mcp {
            let program = self.mcp_program.trim();
            ensure!(!program.is_empty(), "请填写 MCP 服务程序");
            let invocation = if self.presets.include_turn_fields {
                let Invocation::Mcp {
                    name: tool,
                    arguments,
                    ..
                } = self.invocation(route)?
                else {
                    unreachable!()
                };
                Some((tool.context("请填写要保存的工具名称")?, arguments))
            } else {
                None
            };
            Config::Mcp {
                program: program.into(),
                launch_args: self.mcp_launch_args()?,
                invocation,
            }
        } else {
            let paths = if self.presets.include_turn_fields {
                let Invocation::Blender { source, output, .. } = self.invocation(route)? else {
                    unreachable!()
                };
                Some((source, output))
            } else {
                None
            };
            Config::Blender {
                program: self.blend_program.trim().to_owned(),
                paths,
            }
        };
        let preset = Preset {
            name: name.into(),
            config,
        };
        let new_list = change_presets(&data_dir()?, |presets| {
            presets.retain(|item| item.name != preset.name || item.config.route() != route);
            presets.push(preset);
        })?;
        self.presets.presets = Some(new_list);
        self.presets.selection = name.into();
        Ok(())
    }

    fn load_preset(&mut self, preset: Preset) {
        match preset.config {
            Config::Mcp {
                program,
                launch_args,
                invocation,
            } => {
                self.mcp_program = program;
                self.mcp_args =
                    serde_json::to_string(&launch_args).expect("MCP launch args are serializable");
                self.presets.include_turn_fields = invocation.is_some();
                if let Some((tool, arguments)) = invocation {
                    self.mcp_tool = tool;
                    self.mcp_input = arguments.to_string();
                } else {
                    self.mcp_tool.clear();
                    self.mcp_input = "{}".into();
                }
            }
            Config::Blender { program, paths } => {
                self.blend_program = program;
                self.presets.include_turn_fields = paths.is_some();
                if let Some((source, output)) = paths {
                    self.blend_source = source;
                    self.blend_output = output;
                } else {
                    self.blend_source.clear();
                    self.blend_output = "asset.glb".into();
                }
            }
        }
        self.presets.status = format!("已载入 {}", preset.name);
        self.presets.name = preset.name;
    }
}

fn read_presets(root: &Path) -> Result<Vec<Preset>> {
    let file = match fs::File::open(root.join(SETTINGS_NAME)) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(SETTINGS_LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= SETTINGS_LIMIT, "预设文件超过 1 MiB");
    Ok(serde_json::from_slice(&bytes)?)
}

fn change_presets(root: &Path, edit: impl FnOnce(&mut Vec<Preset>)) -> Result<Vec<Preset>> {
    fs::create_dir_all(root)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("tool-presets.lock"))?;
    FileExt::try_lock_exclusive(&lock).context("另一个 PiNode 窗口正在保存预设")?;
    let mut presets = read_presets(root)?;
    edit(&mut presets);
    presets.sort_by(|left, right| left.name.cmp(&right.name));
    let bytes = serde_json::to_vec_pretty(&presets)?;
    ensure!(bytes.len() as u64 <= SETTINGS_LIMIT, "预设文件超过 1 MiB");
    let file = tempfile::NamedTempFile::new_in(root)?;
    use std::io::Write;
    file.as_file().write_all(&bytes)?;
    file.persist(root.join(SETTINGS_NAME))?;
    Ok(presets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_and_removes_named_presets_without_touching_other_tools() -> Result<()> {
        let dir = tempfile::tempdir()?;
        change_presets(dir.path(), |items| {
            items.extend([
                Preset {
                    name: "local".into(),
                    config: Config::Blender {
                        program: String::new(),
                        paths: Some(("in.blend".into(), "out.glb".into())),
                    },
                },
                Preset {
                    name: "local".into(),
                    config: Config::Mcp {
                        program: "node".into(),
                        launch_args: vec!["server.cjs".into()],
                        invocation: None,
                    },
                },
            ])
        })?;
        let loaded = read_presets(dir.path())?;
        assert_eq!(loaded.len(), 2);
        assert!(
            matches!(&loaded[1].config, Config::Mcp { launch_args, invocation: None, .. } if launch_args == &["server.cjs"])
        );
        change_presets(dir.path(), |items| {
            items.retain(|item| item.config.route() != Route::Blender)
        })?;
        assert_eq!(read_presets(dir.path())?.len(), 1);
        Ok(())
    }
}
