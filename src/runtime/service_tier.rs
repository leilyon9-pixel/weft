//! Codex service tier: the one list of choices, which models take them, and
//! the value that leaves the user's own setting alone (`follow`).

use super::executor::{self, ExecutorKind};
use anyhow::{Result, ensure};

pub const FOLLOW: &str = "follow";
pub const STANDARD: &str = "standard";
pub const FAST: &str = "fast";

/// Every choice Weft stores, with its Chinese name.
pub const ALL: [(&str, &str); 3] = [(FOLLOW, "跟随我的设置"), (STANDARD, "普通"), (FAST, "快速")];

/// What to show when Codex drops the fast tier for a model that lacks it.
pub const FAST_UNAVAILABLE: &str = "该模型不支持快速档，已按普通档运行";

pub(crate) fn follow() -> String {
    FOLLOW.into()
}

pub(crate) fn is_follow(tier: &str) -> bool {
    tier == FOLLOW
}

/// Whether the model runs on Codex, the only client with a tier to choose.
pub fn supports(executor: &str, model: &str) -> bool {
    matches!(
        executor::resolve(executor, model),
        Ok((ExecutorKind::Codex, _))
    )
}

/// `快速（fast）`
pub fn label(tier: &str) -> String {
    ALL.iter()
        .find(|(id, _)| *id == tier)
        .map_or_else(|| tier.to_owned(), |(id, name)| format!("{name}（{id}）"))
}

pub fn check_known(tier: &str) -> Result<()> {
    ensure!(
        ALL.iter().any(|(id, _)| *id == tier),
        "服务档只能是 {}",
        ALL.map(|(id, _)| id).join("、")
    );
    Ok(())
}

pub fn check(executor: &str, model: &str, tier: &str) -> Result<()> {
    check_known(tier)?;
    ensure!(
        is_follow(tier) || supports(executor, model),
        "{model} 不支持服务档 {}，只有 Codex 运行的模型可以选",
        label(tier)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_codex_models_take_a_tier() {
        let gpt = "openai-codex/gpt-6.2-sol";
        for tier in [FOLLOW, STANDARD, FAST] {
            check("auto", gpt, tier).unwrap();
        }
        for (executor, model) in [
            ("auto", "anthropic/claude-opus-5-5"),
            ("auto", "google/gemini-4-neon"),
            ("auto", "local/scripted"),
            ("pi", gpt),
        ] {
            check(executor, model, FOLLOW).unwrap();
            let error = check(executor, model, FAST).unwrap_err();
            assert!(error.to_string().contains("快速（fast）"), "{error}");
        }
        assert!(check("auto", gpt, "turbo").is_err());
    }
}
