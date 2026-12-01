use super::super::{App, HOME_LOCK, isolate_home};
use crossterm::event::KeyCode;

/// Settings → Voice's picker: search by voice name/language, then Enter
/// applies speaker AND language from the same row. Esc cancels without
/// touching setup, and the pick persists to `setup.json`.
#[cfg(feature = "speak")]
#[tokio::test]
async fn voice_picker_applies_speaker_and_language_together() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.setup.voice.model_dir = "/models/kokoro-multi-lang-v1_0".into();
    app.setup.voice.speaker = 42;
    app.setup.voice.language = "pt-br".into();

    // Filter by the full voice name and confirm pm_alex: the language comes
    // along. (A bare "alex" also matches the Spanish `em_alex`, so the
    // filter keeps every language a name occurs in.)
    app.open_voice_dialog();
    for ch in "pm_alex".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert!(!app.dialog.visible());
    assert_eq!(app.setup.voice.speaker, 43);
    assert_eq!(app.setup.voice.language, "pt-br");

    // Reopening preselects the configured voice: Enter without typing is a
    // no-op, never a switch to the first catalog row.
    app.open_voice_dialog();
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.voice.speaker, 43);

    // A filter that matches every Portuguese voice starts at the first row
    // (the filter resets the selection); Esc leaves setup untouched.
    app.open_voice_dialog();
    for ch in "pt-br".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    app.handle_voice_dialog_key(KeyCode::Down);
    app.handle_voice_dialog_key(KeyCode::Esc);
    assert_eq!(app.setup.voice.speaker, 43);

    // Down twice from the first Portuguese row lands on pm_santa (44).
    app.open_voice_dialog();
    for ch in "pt-br".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    app.handle_voice_dialog_key(KeyCode::Down);
    app.handle_voice_dialog_key(KeyCode::Down);
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.voice.speaker, 44);
    assert_eq!(app.setup.voice.language, "pt-br");
    let persisted = morpheus::setup::Setup::load();
    assert_eq!(persisted.voice.speaker, 44);

    // An English voice clears the language instead: the bundle's lexicon is
    // the frontend that voice was built around, and an explicit `en-us`
    // would route English through espeak-ng.
    app.open_voice_dialog();
    for ch in "af_heart".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.voice.speaker, 3);
    assert_eq!(app.setup.voice.language, "");
    assert_eq!(app.setup.voice.model_dir, "/models/kokoro-multi-lang-v1_0");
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
    app.setup.voice.model_dir = second.to_string_lossy().into_owned();
    app.setup.voice.speaker = 0;
    app.setup.voice.language = "en-us".into();

    app.open_voice_dialog();
    for ch in "pf_dora".chars() {
        app.handle_voice_dialog_key(KeyCode::Char(ch));
    }
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.voice.speaker, 42);
    assert_eq!(app.setup.voice.language, "pt-br");
    assert_eq!(
        app.setup.voice.model_dir,
        first.to_string_lossy().into_owned()
    );

    // Reopening preselects the voice in its now-configured bundle.
    app.open_voice_dialog();
    assert!(app.handle_voice_dialog_key(KeyCode::Enter));
    assert_eq!(app.setup.voice.speaker, 42);
    assert_eq!(
        app.setup.voice.model_dir,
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
