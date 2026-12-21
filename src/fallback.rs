pub use crate::session::execution::PrimaryHarness;
pub use crate::setup::{FallbackEntry, PromptCorrectorFallback};

pub fn load_fallbacks(setup: &crate::setup::Setup) -> Vec<FallbackEntry> {
    setup.routing.fallbacks.clone()
}

pub fn save_fallbacks(setup: &mut crate::setup::Setup, fallbacks: &[FallbackEntry]) {
    setup.routing.fallbacks = fallbacks.to_vec();
    setup.save();
}

pub fn load_prompt_corrector_fallbacks(
    setup: &crate::setup::Setup,
) -> Vec<PromptCorrectorFallback> {
    setup.routing.fallback_prompt_corrector.clone()
}

pub fn save_prompt_corrector_fallbacks(
    setup: &mut crate::setup::Setup,
    fallbacks: &[PromptCorrectorFallback],
) {
    setup.routing.fallback_prompt_corrector = fallbacks.to_vec();
    setup.save();
}

pub fn load_issue_fallbacks(setup: &crate::setup::Setup) -> Vec<PrimaryHarness> {
    setup.github.delegation.fallback_harness.clone()
}

pub fn save_issue_fallbacks(setup: &mut crate::setup::Setup, fallbacks: &[PrimaryHarness]) {
    setup.github.delegation.fallback_harness = fallbacks.to_vec();
    setup.save();
}
