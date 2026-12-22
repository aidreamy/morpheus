use super::super::{App, HOME_LOCK, isolate_home};
use crossterm::event::KeyCode;
#[cfg(feature = "speak")]
use crossterm::event::{KeyModifiers, MouseEvent as CMouse, MouseEventKind as CKind};

#[cfg(feature = "speak")]
fn mouse(kind: CKind, x: u16, y: u16) -> CMouse {
    CMouse {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

/// The voice picker is a shared list box, so it must follow the pointer and
/// the wheel exactly like `/models`. The app dispatch used to whitelist only
/// the model and agent-config boxes, so neither gesture ever reached it -
/// the highlight stayed on the row the keyboard had left it on.
#[cfg(feature = "speak")]
#[tokio::test]
async fn voice_picker_follows_the_pointer_and_the_wheel_through_app_dispatch() {
    use crate::component::list_dialog::FilterState;
    use crate::ui::dialogs::DialogType;
    use crate::ui::voice_list;

    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.setup.tts.model_dir = "/models/kokoro-multi-lang_v1_0".into();
    app.setup.tts.speaker = 42;
    app.setup.tts.language = "pt-br".into();
    app.set_test_size(100, 40);
    app.open_voice_dialog();

    // The painted geometry: the SAME shared layout the hit-test runs, so a
    // hover on the first visible voice row lands on that voice.
    let area = app.terminal_size();
    let (x, first_row_y, first_voice, listed) = {
        let d = app.dialog.current().expect("voice picker open");
        let DialogType::VoiceList {
            voices,
            current,
            filter,
        } = &d.dialog_type
        else {
            panic!("expected the voice picker on top");
        };
        let matching = voice_list::filtered(voices, &filter.filter);
        let rows = voice_list::rows(&matching, *current);
        let layout = FilterState::default().layout(
            voice_list::visual_index(&rows, filter.selected),
            rows.len(),
            usize::MAX,
            50,
            30,
            area,
            false,
            true,
        );
        // Headers occupy visual rows but carry no selection index: walk the
        // painted window until a voice row shows up.
        let visual = (layout.scroll_offset..layout.scroll_offset + layout.max_visible as usize)
            .find(|&visual| voice_list::index_at_visual(&rows, visual).is_some())
            .expect("a visible voice row");
        (
            layout.x + 2,
            layout.row_y(visual),
            voice_list::index_at_visual(&rows, visual).expect("a voice row"),
            matching.len(),
        )
    };
    let selected = |app: &App| {
        let d = app.dialog.current().expect("voice picker open");
        let DialogType::VoiceList { filter, .. } = &d.dialog_type else {
            panic!("expected the voice picker on top");
        };
        filter.selected
    };

    app.handle_mouse_event(mouse(CKind::Moved, x, first_row_y))
        .expect("hover handled");
    assert_eq!(selected(&app), first_voice);

    // The wheel walks the same filtered rows the keyboard walks, and it never
    // confirms: the dialog stays open with the next row highlighted. The
    // 50 ms debounce (fast emitters send several events per tick) needs a
    // pause between notches, exactly like a real terminal.
    std::thread::sleep(std::time::Duration::from_millis(60));
    app.handle_mouse_event(mouse(CKind::ScrollDown, x, first_row_y))
        .expect("wheel handled");
    assert_eq!(selected(&app), (first_voice + 1) % listed);
    assert!(app.dialog.visible());
    std::thread::sleep(std::time::Duration::from_millis(60));
    app.handle_mouse_event(mouse(CKind::ScrollUp, x, first_row_y))
        .expect("wheel handled");
    assert_eq!(selected(&app), first_voice);
    assert!(app.dialog.visible());
}

/// Settings → TTS's picker: search by voice name/language, then Enter
/// applies speaker AND language from the same row. Esc cancels without
/// touching setup, and the pick persists to `setup.json`.
#[cfg(feature = "speak")]
#[tokio::test]
async fn voice_picker_applies_speaker_and_language_together() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.setup.tts.model_dir = "/models/kokoro-multi-lang-v1_0".into();
    app.setup.tts.speaker = 42;
    app.setup.tts.language = "pt-br".into();

    // Filter by the full voice name and confirm pm_alex: the language comes
    // along. (A bare "alex" also matches the Spanish `em_alex`, so the
    // filter keeps every language a name occurs in.)
    app.open_voice_dialog();
    for ch in "pm_alex".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert!(!app.dialog.visible());
    assert_eq!(app.setup.tts.speaker, 43);
    assert_eq!(app.setup.tts.language, "pt-br");

    // Reopening preselects the configured voice: Enter without typing is a
    // no-op, never a switch to the first catalog row.
    app.open_voice_dialog();
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 43);

    // A filter that matches every Portuguese voice starts at the first row
    // (the filter resets the selection); Esc leaves setup untouched.
    app.open_voice_dialog();
    for ch in "pt-br".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    app.handle_voice_dialog_key(KeyCode::Down);
    app.handle_voice_dialog_key(KeyCode::Esc);
    assert_eq!(app.setup.tts.speaker, 43);

    // Down twice from the first Portuguese row lands on pm_santa (44).
    app.open_voice_dialog();
    for ch in "pt-br".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    app.handle_voice_dialog_key(KeyCode::Down);
    app.handle_voice_dialog_key(KeyCode::Down);
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 44);
    assert_eq!(app.setup.tts.language, "pt-br");
    let persisted = morpheus::setup::Setup::load();
    assert_eq!(persisted.tts.speaker, 44);

    // An English voice clears the language instead: the bundle's lexicon is
    // the frontend that voice was built around, and an explicit `en-us`
    // would route English through espeak-ng.
    app.open_voice_dialog();
    for ch in "af_heart".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 3);
    assert_eq!(app.setup.tts.language, "");
    assert_eq!(app.setup.tts.model_dir, "/models/kokoro-multi-lang-v1_0");
}

#[cfg(feature = "speak")]
#[tokio::test]
async fn voice_picker_keeps_the_current_speaker_when_saving_fails() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.setup.tts.model_dir = "/models/kokoro-multi-lang-v1_0".into();
    app.setup.tts.speaker = 42;
    assert!(app.setup.save());
    let blocked_tempfile = morpheus::setup::config_dir_override().join("setup.json.tmp");
    std::fs::create_dir(&blocked_tempfile).unwrap();

    app.open_voice_dialog();
    for ch in "pm_alex".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 42);
    assert_eq!(morpheus::setup::Setup::load().tts.speaker, 42);
    assert!(app.is_voice_dialog_visible());

    std::fs::remove_dir(blocked_tempfile).unwrap();
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 43);
    assert_eq!(morpheus::setup::Setup::load().tts.speaker, 43);
    assert!(!app.is_voice_dialog_visible());
}

/// A v1.1 installation has no Portuguese voice. The picker still lists the
/// v1.0 bundle installed beside it, and confirming one of its voices switches
/// `model_dir` - the user never edits `setup.json` to reach the languages the
/// recommended bundle lacks.
#[cfg(feature = "speak")]
#[tokio::test]
async fn picking_a_voice_from_another_installed_bundle_switches_the_bundle() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let models = tempfile::tempdir().unwrap();
    let bundle = |name: &str| {
        let dir = models.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for file in [
            "model.onnx",
            "tokens.txt",
            "voices.bin",
            "lexicon-us-en.txt",
        ] {
            std::fs::write(dir.join(file), b"").unwrap();
        }
        dir
    };
    let first = bundle("kokoro-multi-lang-v1_0");
    let second = bundle("kokoro-multi-lang-v1_1");

    let mut app = App::new("/tmp".to_string());
    app.setup.tts.model_dir = second.to_string_lossy().into_owned();
    app.setup.tts.speaker = 0;
    app.setup.tts.language = "en-us".into();

    app.open_voice_dialog();
    for ch in "pf_dora".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 42);
    assert_eq!(app.setup.tts.language, "pt-br");
    assert_eq!(
        app.setup.tts.model_dir,
        first.to_string_lossy().into_owned()
    );

    // Reopening preselects the voice in its now-configured bundle.
    app.open_voice_dialog();
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.tts.speaker, 42);
    assert_eq!(
        app.setup.tts.model_dir,
        first.to_string_lossy().into_owned()
    );
}

/// Models installed by the pre-rename binary under `~/.cache/cosh` or
/// `~/.local/share/cosh/speak` are still complete installs: `/download` must
/// report them installed and the picker must list their voices.
#[cfg(feature = "speak")]
#[test]
fn legacy_cosh_bundles_stay_visible_to_the_picker_and_router() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
    let cache = home.join(".cache");
    let data = home.join(".local").join("share");
    // BaseDirs honors XDG over HOME; pin both to the scratch home so the
    // legacy roots are the ones this test creates.
    unsafe {
        std::env::set_var("XDG_CACHE_HOME", &cache);
        std::env::set_var("XDG_DATA_HOME", &data);
    }
    let bundle = |dir: &std::path::Path| {
        std::fs::create_dir_all(dir).unwrap();
        for file in [
            "model.onnx",
            "tokens.txt",
            "voices.bin",
            "lexicon-us-en.txt",
        ] {
            std::fs::write(dir.join(file), b"").unwrap();
        }
        dir.to_path_buf()
    };
    let current_v11 = bundle(&cache.join("morpheus/models/kokoro-multi-lang-v1_1"));
    let legacy_v10 = bundle(&cache.join("cosh/models/kokoro-multi-lang-v1_0"));
    let legacy_int8_v10 = bundle(&data.join("cosh/speak/models/kokoro-int8-multi-lang-v1_0"));

    let found = morpheus::speak::all_installed_bundles();
    assert_eq!(
        found,
        vec![current_v11.clone(), legacy_v10.clone(), legacy_int8_v10]
    );

    use morpheus::speak::install::BUNDLES;
    assert_eq!(BUNDLES[0].installed_dir().as_ref(), Some(&current_v11));
    assert_eq!(BUNDLES[1].installed_dir().as_ref(), Some(&legacy_v10));

    let voices = morpheus::setup::voice::voice_choices("");
    assert_eq!(voices.len(), 103 + 54);
    assert!(voices.iter().any(|voice| voice.name == "pf_dora"));
    assert!(voices.iter().any(|voice| voice.name == "af_maple"));
}
