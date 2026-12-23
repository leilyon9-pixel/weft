//! Loops over a list: where one stands, told from the step records, and what
//! its steps are handed.

use super::*;

/// The items of a list: one a line, blank lines aside.
pub(super) fn items(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

/// The list an agent delivered, as it is stored: line breaks within an item
/// become spaces.
pub(super) fn delivered(value: &Value) -> Result<String> {
    let listed = value.as_array().context("清单要交字符串数组")?;
    let mut lines = Vec::new();
    for item in listed {
        let item = item.as_str().context("清单的每一项要是文字")?;
        let line = items(item).join(" ");
        if !line.is_empty() {
            lines.push(line);
        }
    }
    Ok(lines.join("\n"))
}

/// The list a command wrote, which must have at least one item.
pub(super) fn written(file: &Path) -> Result<PathBuf> {
    ensure!(file.is_file(), "没有写出清单文件：{}", file.display());
    let text = fs::read_to_string(file)
        .with_context(|| format!("无法读取清单 {}", file.display()))?;
    ensure!(!items(&text).is_empty(), "清单是空的：{}", file.display());
    Ok(file.to_owned())
}

/// The newest step of `node` that passed and still counts.
fn passed<'a>(steps: &'a [Step], node: &str) -> Option<&'a Step> {
    steps
        .iter()
        .rfind(|s| !s.superseded && s.node == node && s.status == StepStatus::Passed)
}

impl Flow {
    /// The item `node` is to work on next, if it is in a loop whose list is
    /// there. An item is done once the node that ends the loop passed for it.
    pub(super) fn current_item(
        &self,
        workflow: &Workflow,
        node: &str,
        steps: &[Step],
    ) -> Result<Option<Item>> {
        let Some((end, _)) = workflow.each_of(node) else {
            return Ok(None);
        };
        let Some(each) = &end.each else {
            return Ok(None);
        };
        let (source, output) = split_ref(&each.list).context("清单引用格式有误")?;
        let since = workflow
            .loop_sources(end)
            .into_iter()
            .filter_map(|id| passed(steps, id))
            .map(|s| s.id)
            .max();
        let (Some(since), Some(list)) = (since, passed(steps, source)) else {
            return Ok(None);
        };
        let Some(found) = self.outputs(list.id)?.into_iter().find(|o| o.name == output) else {
            return Ok(None);
        };
        let text = fs::read_to_string(&found.path).context("无法读取清单")?;
        let list = items(&text);
        // A pass that finished the run did not move the loop on.
        let done = steps
            .iter()
            .filter(|s| {
                !s.superseded
                    && s.node == end.id
                    && s.status == StepStatus::Passed
                    && s.ending.is_none()
            })
            .filter_map(|s| s.item.as_ref())
            .filter(|item| item.each == end.id && item.since == since)
            .map(|item| item.index)
            .max()
            .unwrap_or(0);
        let index = (done + 1).min(list.len());
        let Some(text) = index.checked_sub(1).map(|at| list[at].to_owned()) else {
            return Ok(None);
        };
        Ok(Some(Item {
            each: end.id.clone(),
            since,
            index,
            total: list.len(),
            text,
        }))
    }

    /// The latest version of an output within this run, if there is one yet.
    /// `reader` is the item of the step that reads: inside one loop only what
    /// was made for the same item counts.
    pub(super) fn input(
        &self,
        session: &Session,
        name: &str,
        reader: Option<&Item>,
    ) -> Result<Option<Input>> {
        if name == REQUIREMENT {
            let path = super::revise::requirement_file(&session.dir);
            return Ok(Some(Input {
                name: name.into(),
                from_step: None,
                fingerprint: fingerprint(&fs::read(&path)?)?,
                path,
                feedback: false,
            }));
        }
        if name == ITEM {
            return reader.map(|item| self.item_input(session, item)).transpose();
        }
        let (node, output) = split_ref(name).context("产出引用格式有误")?;
        let same_loop = reader.filter(|item| {
            session
                .workflow
                .each_of(node)
                .is_some_and(|(end, _)| end.id == item.each)
        });
        for step in self.active_steps(session.run.id)?.iter().rev() {
            if step.node != node || same_loop.is_some_and(|item| step.item.as_ref() != Some(item)) {
                continue;
            }
            if let Some(found) = self
                .outputs(step.id)?
                .into_iter()
                .find(|o| o.name == output)
            {
                return Ok(Some(Input {
                    name: name.into(),
                    from_step: Some(step.id),
                    path: found.path,
                    feedback: false,
                    fingerprint: found.fingerprint,
                }));
            }
            // A missing output on the current attempt must not revive an older one.
            break;
        }
        Ok(None)
    }

    /// The text of the item, in a file of its own.
    fn item_input(&self, session: &Session, item: &Item) -> Result<Input> {
        let dir = session.dir.join("items");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}-{}-{}.txt", item.each, item.since, item.index));
        fs::write(&path, &item.text)?;
        let end = session.workflow.node(&item.each)?;
        let list = &end.each.as_ref().context("这一步不在循环里")?.list;
        let (source, _) = split_ref(list).context("清单引用格式有误")?;
        let steps = self.steps(session.run.id)?;
        Ok(Input {
            name: ITEM.into(),
            from_step: passed(&steps, source).map(|s| s.id),
            fingerprint: fingerprint(item.text.as_bytes())?,
            path,
            feedback: false,
        })
    }
}
