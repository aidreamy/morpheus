use std::{path::PathBuf, time::Duration};

use super::{Loaded, RefreshTrigger, workspace::RuleTarget};

pub(super) async fn load(root: PathBuf, trigger: RefreshTrigger) -> Loaded {
    if matches!(trigger, RefreshTrigger::Requested) {
        tokio::time::sleep(Duration::from_millis(350)).await;
    }
    let lock = root.join("agents.lock");
    let (snapshot, history) = morpheus::github::dashboard::mock::sample();
    Loaded {
        repository_id: 1.try_into().expect("nonzero fixture ID"),
        snapshot,
        rule_root: Some(RuleTarget::new(root, lock)),
        history,
        cached: false,
        private: false,
        history_problem: None,
    }
}
