use super::{App, HOME_LOCK, isolate_home};
use crate::app::gateway_recommendation::{DeviceSignInEvent, SignInOrigin};
use aiface::connector::has_api_key;

fn new_cmd() -> crate::ui::slash_menu::SlashCommand {
    crate::ui::slash_menu::SlashCommand {
        name: "new".into(),
        desc: String::new(),
    }
}

/// The one-time-offer marker lives under the platform data-local dir - the
/// SAME path production reads (`BaseDirs` re-resolves per call, so tests
/// that redirect `$HOME` through `isolate_home` hit the scratch copy).
fn marker_path() -> std::path::PathBuf {
    let dirs = directories::BaseDirs::new().expect("home dirs resolve");
    dirs.data_local_dir()
        .join("morpheus/gateway-recommendation")
}

fn write_marker(answer: &str) {
    let path = marker_path();
    std::fs::create_dir_all(path.parent().unwrap()).expect("create marker dir");
    std::fs::write(&path, answer).expect("write marker");
}

fn read_marker() -> Option<Vec<u8>> {
    std::fs::read(marker_path()).ok()
}

/// An app pinned to a non-local provider inside an active session - the
/// state the offer path requires (`Session` route, cloud provider).
fn session_app(provider: &str) -> App {
    let mut app = App::new("/tmp".to_string());
    app.run_slash_command(&new_cmd());
    app.llm_config.provider = provider.to_string();
    app
}

/// REGRESSION (bug 1 - the box reappeared after every reboot): declining
/// used to set only the in-memory latch, so the NEXT launch re-offered.
/// The decline must burn the marker WITH its answer and silence every
/// later offer path - error-driven AND pre-send.
#[tokio::test]
async fn declined_offer_burns_the_marker_and_stays_silent_after_reboot() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    assert!(
        !marker_path().exists(),
        "scratch home must start without a marker"
    );

    // First failure on a fresh install: the one-time offer fires.
    let mut app = session_app("openai");
    app.maybe_offer_gateway_on_error("connection reset by peer");
    assert!(
        app.free_gateway_dialog.visible,
        "the first failure of the install must offer the gateway"
    );

    // Decline (No): the answer is PERSISTED, not just latched in memory.
    app.free_gateway_dialog.selected = 1;
    app.commit_gateway_choice();
    assert_eq!(
        read_marker().as_deref(),
        Some(b"declined".as_slice()),
        "declining must burn the marker with the `declined` answer"
    );

    // "Reboot": a fresh App in the same install. The in-memory latch is
    // gone; the marker is what must keep the box down - on the error path…
    let mut rebooted = session_app("openai");
    rebooted.maybe_offer_gateway_on_error("401 unauthorized");
    assert!(
        !rebooted.free_gateway_dialog.visible,
        "a declined install must never re-offer, not even on an auth-shaped error"
    );
    // …AND on the pre-send path (`gateway_recommendation_offers`).
    assert!(
        rebooted.gateway_recommendation_offers(false).is_none(),
        "a declined install must not reopen the offer on a keyless send"
    );
}

/// The one-time guarantee must keep working when the marker was never
/// burned: the first failure offers regardless of error shape.
#[tokio::test]
async fn first_failure_without_marker_still_offers() {
    let _guard = HOME_LOCK.lock();
    isolate_home();

    let mut app = session_app("openai");
    app.maybe_offer_gateway_on_error("connection reset by peer");
    assert!(
        app.free_gateway_dialog.visible,
        "first-install failure must surface the one-time offer"
    );
}

/// REGRESSION (repeated offer): the box used to reappear on every
/// auth-shaped provider error because the marker only burned on an ANSWER.
/// Showing it now burns the marker, so an Esc'd (or ignored) offer is spent
/// and the same error can never bring it back.
#[tokio::test]
async fn offer_shows_once_and_never_returns_after_dismissal() {
    let _guard = HOME_LOCK.lock();
    isolate_home();

    let mut app = session_app("openai");
    app.maybe_offer_gateway_on_error("401 unauthorized");
    assert!(
        app.free_gateway_dialog.visible,
        "the first failure must show the offer"
    );

    // Dismiss without answering: the marker is already burned on display.
    // (`hide` is the answer-less close path; Esc is ignored mid-stream.)
    app.free_gateway_dialog.hide();
    assert!(!app.free_gateway_dialog.visible);
    assert_eq!(
        read_marker().as_deref(),
        Some(b"shown".as_slice()),
        "showing the box must burn the one-time marker"
    );

    // The SAME error repeats: the offer must stay down.
    app.maybe_offer_gateway_on_error("401 unauthorized");
    assert!(
        !app.free_gateway_dialog.visible,
        "a dismissed offer must never reappear on a later provider error"
    );
}

/// REGRESSION (bug 2 - the heuristic DELETED working credentials): an
/// auth-shaped error must never wipe the keyring entries (access AND
/// refresh) before asking anyone. Heuristics must never be destructive: the
/// stored credential a machine had before the error must still be there
/// after it. The test is keyring-neutral: it snapshots
/// `has_api_key("copilot")` and asserts the error path changed NOTHING - on
/// machines with a stored token (the regression's victim) or without one
/// (CI), before == after. An already-answered install also stays silent.
#[tokio::test]
async fn auth_error_never_deletes_gateway_credentials_and_stays_silent() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    // An install already shown/answered the one-time offer.
    write_marker("authorized");
    let had_credential = has_api_key("copilot", Some(morpheus::KEYRING_SERVICE));

    let mut app = session_app("copilot");
    app.maybe_offer_gateway_on_error("401 unauthorized");
    assert!(
        !app.free_gateway_dialog.visible,
        "the one-time offer must never reappear after it was shown"
    );
    assert_eq!(
        has_api_key("copilot", Some(morpheus::KEYRING_SERVICE)),
        had_credential,
        "the error heuristic must not change stored credentials"
    );
}

/// An answered install stays quiet on transient errors - even while the
/// marker says `authorized`. Only a DEAD gateway credential (charm +
/// auth-shaped) re-opens the offer.
#[tokio::test]
async fn transient_error_after_authorization_stays_silent() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    write_marker("authorized");

    let mut app = session_app("openai");
    app.maybe_offer_gateway_on_error("request timed out after 30s");
    assert!(
        !app.free_gateway_dialog.visible,
        "transient errors must not nag an already-answered install"
    );
}

/// REGRESSION: the `Authorized` completion rewrote the live provider/model
/// unconditionally - a user who Esc'd the sign-in and picked another model
/// (or another session) had that choice silently clobbered when the
/// background flow finished. The rewrite only happens when the completion
/// actually takes over the UI (idle session + picker or parked message).
#[tokio::test]
async fn authorized_completion_without_takeover_keeps_the_live_model() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = session_app("openai");
    app.llm_config.model = Some("user-model".into());
    app.llm_config.reasoning = Some("low".into());

    let tx = app.gateway_event_tx.clone();
    let _ = tx.send(DeviceSignInEvent::Authorized {
        origin: SignInOrigin::GatewayOffer,
        provider: "charm".to_string(),
    });
    app.pump_gateway_events();

    assert_eq!(
        app.llm_config.provider, "openai",
        "no takeover: the user's provider must survive the background completion"
    );
    assert_eq!(
        app.llm_config.model.as_deref(),
        Some("user-model"),
        "no takeover: the user's model must survive the background completion"
    );
    assert_eq!(
        app.llm_config.reasoning.as_deref(),
        Some("low"),
        "the previous model's reasoning must not leak onto the gateway config"
    );
}

/// The flip side: with a parked message, the completion DOES take over -
/// provider charm, model reset, and the stale reasoning cleared.
#[tokio::test]
async fn authorized_completion_with_parked_message_takes_over() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = session_app("openai");
    app.llm_config.model = Some("user-model".into());
    app.llm_config.reasoning = Some("low".into());
    app.pending_gateway_message = Some("hello".into());

    let tx = app.gateway_event_tx.clone();
    let _ = tx.send(DeviceSignInEvent::Authorized {
        origin: SignInOrigin::GatewayOffer,
        provider: "charm".to_string(),
    });
    app.pump_gateway_events();

    assert_eq!(app.llm_config.provider, "charm");
    assert_eq!(app.llm_config.model, None);
    assert_eq!(
        app.llm_config.reasoning, None,
        "the old model's reasoning must not apply to the gateway default"
    );
}

/// REGRESSION (mouse/Ctrl+C stealing): the box can stay `visible` while a
/// MODAL is stacked on top - the gateway hit-tests must yield to the modal
/// instead of consuming presses aimed at it.
#[tokio::test]
async fn gateway_hit_tests_yield_to_a_stacked_modal() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = session_app("openai");
    app.maybe_offer_gateway_on_error("connection reset by peer");
    assert!(app.free_gateway_dialog.visible);

    // A point inside the drawn box: the box claims it while it is alone.
    let area = app.free_gateway_dialog_area();
    let inside = (area.x + 2, area.y + 2);
    assert!(
        app.gateway_dialog_contains(inside.0, inside.1),
        "fixture: the point must sit inside the drawn box"
    );

    // A modal on top takes over: the gateway hit-tests yield.
    app.dialog.show(crate::ui::dialogs::DialogType::Confirm {
        message: "modal on top".into(),
    });
    assert!(
        !app.gateway_dialog_contains(inside.0, inside.1),
        "a modal owns the screen; the gateway box must not intercept its presses"
    );
    assert!(
        !app.gateway_dialog_owns_drag(),
        "drag ownership yields to a stacked modal too"
    );
}

/// The shipped offer recommends GitHub Copilot only: it opens with the
/// copilot provider active (the single gateway the dispatch signs in to).
#[tokio::test]
async fn the_offer_opens_on_the_single_github_recommendation() {
    let _guard = HOME_LOCK.lock();
    isolate_home();

    let mut app = session_app("openai");
    app.maybe_offer_gateway_on_error("connection reset by peer");
    assert!(app.free_gateway_dialog.visible);
    assert_eq!(
        app.free_gateway_dialog.active_offer().unwrap().provider,
        "copilot",
        "GitHub Copilot is the only offered gateway"
    );
}

/// The `Authorized` completion switches the live config to the provider the
/// event SAYS it signed in for - not hardcoded charm. GitHub's token lands
/// in the keyring and the takeover routes the parked message through copilot.
#[tokio::test]
async fn authorized_completion_switches_to_the_provider_it_signed_in() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = session_app("openai");
    app.pending_gateway_message = Some("hello".into());

    let tx = app.gateway_event_tx.clone();
    let _ = tx.send(DeviceSignInEvent::Authorized {
        origin: SignInOrigin::GatewayOffer,
        provider: "copilot".to_string(),
    });
    app.pump_gateway_events();

    assert_eq!(
        app.llm_config.provider, "copilot",
        "the takeover must target the provider whose token just landed"
    );
    assert_eq!(app.llm_config.model, None);
}

/// A `Failed` completion from ANY provider restores the parked message,
/// hides the box and never burns the marker - the provider-neutral event
/// shape must treat copilot's failure exactly like charm's.
#[tokio::test]
async fn failed_completion_restores_the_message_and_never_burns_the_marker() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = session_app("openai");
    app.pending_gateway_message = Some("hello".into());
    app.gateway_signing_in = true; // fixture: a flow was in flight

    let tx = app.gateway_event_tx.clone();
    let _ = tx.send(DeviceSignInEvent::Failed {
        origin: SignInOrigin::GatewayOffer,
        provider: "copilot".to_string(),
        error: "device flow denied".into(),
    });
    app.pump_gateway_events();

    assert!(
        !app.gateway_signing_in,
        "a failed flow must release the latch"
    );
    assert!(!app.free_gateway_dialog.visible);
    assert!(
        !marker_path().exists(),
        "a failure is NOT an answer: the one-time offer must stay due"
    );
}

/// An `authorized` marker re-arms nothing: even a dead gateway credential
/// must not bring the box back. The offer is shown at most once per install.
#[tokio::test]
async fn dead_gateway_credential_never_reoffers() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    write_marker("authorized");

    let mut app = session_app("copilot");
    app.maybe_offer_gateway_on_error("401 unauthorized");
    assert!(
        !app.free_gateway_dialog.visible,
        "the one-time offer must never reappear, not even for a dead credential"
    );
}
