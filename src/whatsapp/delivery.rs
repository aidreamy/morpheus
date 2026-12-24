//! Send each completed reply as its own WhatsApp message.

use morpheus_whatsapp::{ChatId, IncomingMessage, WhatsApp};

/// Set only while the request is in flight. WhatsApp expires the indicator
/// when refreshes stop, so finishing one request cannot clear another's state.
pub(super) async fn show_typing(link: &WhatsApp, chat: &ChatId) {
    const REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(2_500);
    loop {
        if let Err(error) = link.set_typing(chat, true).await {
            log::debug!("morpheus whatsapp: could not show the typing state in {chat}: {error}");
        }
        tokio::time::sleep(REFRESH_INTERVAL).await;
    }
}

pub(super) async fn send(
    link: &WhatsApp,
    chat: &ChatId,
    original: Option<&IncomingMessage>,
    reply: String,
) {
    if reply.trim().is_empty() {
        return;
    }
    log::info!(
        "morpheus whatsapp: sending reply to {} ({} chars)",
        chat,
        reply.len()
    );
    let result = match original {
        Some(original) => link.reply_text(original, reply).await,
        None => link.send_text(chat, reply).await,
    };
    match result {
        Ok(sent) => log::info!(
            "morpheus whatsapp: send_text ok id={} to={}",
            sent.id,
            sent.to
        ),
        Err(error) => log::warn!("morpheus whatsapp: reply to {chat} failed: {error}"),
    }
}
