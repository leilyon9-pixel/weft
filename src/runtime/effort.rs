//! Reasoning effort: the one list of levels, what each model accepts of them,
//! and the value that leaves the client's own setting alone (`off`).
//!
//! Sources, checked 2026-12: `claude --help` 2.1.332 and the Claude Code
//! model configuration docs; the Codex 0.172.0 model catalog (its `ultra` and
//! `persistent` modes are about delegating and running on, not depth); and
//! `agy --effort` 1.6.2 with its own `/effort` report.

use super::executor::{self, ExecutorKind};
use anyhow::{Result, ensure};

/// Every level Weft stores, weakest first, with its Chinese name.
pub const ALL: [(&str, &str); 7] = [
    ("off", "不设置"),
    ("minimal", "极低"),
    ("low", "低"),
    ("medium", "中"),
    ("high", "高"),
    ("xhigh", "超高"),
    ("max", "最高"),
];

const EVERY: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
const FULL: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const NONE: &[&str] = &["off"];

/// The levels this model can be run at. Only `["off"]` means it cannot be
/// adjusted. Pi, the offline test path, takes every level.
pub fn levels(executor: &str, model: &str) -> &'static [&'static str] {
    match executor::resolve(executor, model) {
        Ok((ExecutorKind::Claude, id)) => claude(&id),
        Ok((ExecutorKind::Codex, _)) => FULL,
        Ok((ExecutorKind::Agy, id)) => gemini(&id),
        Ok((ExecutorKind::Pi, _)) | Err(_) => EVERY,
    }
}

fn claude(id: &str) -> &'static [&'static str] {
    if id.starts_with("claude-3") {
        return NONE;
    }
    let Some((family, version)) = id
        .strip_prefix("claude-")
        .and_then(|rest| rest.split_once('-'))
    else {
        return FULL;
    };
    let mut parts = version.split('-');
    if parts.next() != Some("4") {
        return FULL;
    }
    // A long second part is the release date of the first 4.0 models.
    let minor = parts
        .next()
        .filter(|part| part.len() <= 2)
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0);
    match (family, minor) {
        ("haiku", _) | (_, 0..=5) => NONE,
        (_, 6) => &["low", "medium", "high", "max"],
        _ => FULL,
    }
}

/// The model ID without the level `agy models` appends to it.
pub(super) fn gemini_family(id: &str) -> &str {
    match id.rsplit_once('-') {
        Some((family, "low" | "medium" | "high" | "xhigh")) => family,
        _ => id,
    }
}

/// An ID with a level suffix fixes the level: `agy` rejects any other
/// `--effort` for it. A bare family ID takes the family's levels.
fn gemini(id: &str) -> &'static [&'static str] {
    match &id[gemini_family(id).len()..] {
        "-low" => &["low"],
        "-medium" => &["medium"],
        "-high" => &["high"],
        "-xhigh" => &["xhigh"],
        _ if id.contains("orchestrator") => NONE,
        _ if matches!(id, "gemini-4-neon" | "gemini-helium" | "gemini-4-hydrogen") => {
            &["low", "medium", "high", "xhigh"]
        }
        _ => &["low", "medium", "high"],
    }
}

/// `中（medium）`
pub fn label(level: &str) -> String {
    ALL.iter()
        .find(|(id, _)| *id == level)
        .map_or_else(|| level.to_owned(), |(id, name)| format!("{name}（{id}）"))
}

/// The level a new definition or conversation starts with.
pub fn default_for(executor: &str, model: &str) -> &'static str {
    let levels = levels(executor, model);
    if levels.contains(&"medium") {
        "medium"
    } else {
        levels[0]
    }
}

pub fn check(executor: &str, model: &str, effort: &str) -> Result<()> {
    let levels = levels(executor, model);
    ensure!(
        levels.contains(&effort),
        "{model} 不支持强度 {effort}，可选：{}",
        levels
            .iter()
            .map(|level| label(level))
            .collect::<Vec<_>>()
            .join("、")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_follow_the_provider_and_model() {
        let of = |model| levels("auto", model);
        assert_eq!(of("anthropic/claude-opus-5-5"), FULL);
        assert_eq!(of("anthropic/sonnet"), FULL);
        assert_eq!(of("anthropic/claude-opus-4-7"), FULL);
        assert!(!of("anthropic/claude-sonnet-4-6").contains(&"xhigh"));
        for model in [
            "anthropic/claude-haiku-4-5-20251001",
            "anthropic/claude-sonnet-4-20250514",
            "anthropic/claude-opus-4-1",
            "anthropic/claude-3-7-sonnet",
            "google/gemini-pro-orchestrator",
        ] {
            assert_eq!(of(model), NONE, "{model}");
        }
        assert_eq!(of("openai-codex/gpt-6.2-sol"), FULL);
        assert_eq!(of("google/gemini-4-neon-low"), ["low"]);
        assert!(of("google/gemini-4-neon").contains(&"xhigh"));
        assert!(!of("google/gemini-4-carbon").contains(&"xhigh"));
        assert_eq!(of("local/scripted"), EVERY);
        assert_eq!(EVERY, ALL.map(|(id, _)| id));
        assert_eq!(default_for("auto", "google/gemini-4-neon-high"), "high");
        let error = check("auto", "openai-codex/gpt-6.2-sol", "off").unwrap_err();
        assert!(error.to_string().contains("低（low）"), "{error}");
    }
}
