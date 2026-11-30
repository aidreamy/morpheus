use morpheus::{
    harness::HarnessEvent,
    types::now_ms,
    usage::{UsageRecord, UsageStore},
};

pub(super) fn record(session_id: &str, event: &HarnessEvent) -> Option<UsageRecord> {
    let HarnessEvent::Usage {
        usage,
        provider,
        model,
        reported_cost,
        reported_cost_credits,
        ..
    } = event
    else {
        return None;
    };

    Some(UsageRecord {
        id: 0,
        ts: now_ms(),
        session_id: session_id.to_owned(),
        provider: provider.clone(),
        model: model.clone(),
        usage: *usage,
        cost_usd: *reported_cost,
        cost_credits: *reported_cost_credits,
    })
}

pub(super) fn append(record: &UsageRecord) {
    UsageStore::new().append(record);
}
