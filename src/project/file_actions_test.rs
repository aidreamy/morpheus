use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "morpheus-file-actions-{tag}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn relative_path_strips_the_root_and_falls_back_outside_it() {
    let root = Path::new("/tmp/project");
    assert_eq!(
        relative_path(root, &root.join("src/main.rs")),
        PathBuf::from("src/main.rs")
    );
    let outside = Path::new("/tmp/other/file.rs");
    assert_eq!(relative_path(root, outside), outside.to_path_buf());
}

#[test]
fn gitignore_appends_once_and_creates_the_file() {
    let root = temp_root("gitignore");
    let file = root.join("src");
    fs::create_dir(&file).unwrap();
    fs::write(file.join("main.rs"), "").unwrap();

    assert_eq!(
        add_to_gitignore(&root, &file.join("main.rs")).unwrap(),
        GitignoreOutcome::Added
    );
    assert_eq!(
        add_to_gitignore(&root, &file.join("main.rs")).unwrap(),
        GitignoreOutcome::AlreadyPresent
    );
    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        "src/main.rs\n"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn gitignore_registers_directories_with_a_trailing_slash() {
    let root = temp_root("gitignore-dir");
    let dir = root.join("target");
    fs::create_dir(&dir).unwrap();

    add_to_gitignore(&root, &dir).unwrap();

    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        "target/\n"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn gitignore_escapes_pattern_characters() {
    let root = temp_root("gitignore-escape");
    let dir = root.join("a[1]");
    fs::create_dir(&dir).unwrap();

    add_to_gitignore(&root, &dir.join("!weird*file?.txt")).unwrap();

    assert_eq!(
        fs::read_to_string(root.join(".gitignore")).unwrap(),
        "a\\[1\\]/!weird\\*file\\?.txt\n"
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn delete_path_removes_files_and_directory_trees() {
    let root = temp_root("delete");
    let file = root.join("file.txt");
    fs::write(&file, "x").unwrap();
    delete_path(&file).unwrap();
    assert!(!file.exists());

    let dir = root.join("nested");
    fs::create_dir_all(dir.join("deeper")).unwrap();
    fs::write(dir.join("deeper/file.txt"), "x").unwrap();
    delete_path(&dir).unwrap();
    assert!(!dir.exists());
    fs::remove_dir_all(&root).unwrap();
}
