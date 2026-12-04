use super::{App, HOME_LOCK, isolate_home};
use crate::left_panel::Mode;
use crate::left_panel::file_explorer::FileExplorerView;
use crossterm::event::{
    KeyModifiers, MouseButton as CBtn, MouseEvent as CMouse, MouseEventKind as CKind,
};

fn mouse(kind: CKind, x: u16, y: u16) -> CMouse {
    CMouse {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

/// The explorer is the left panel's mouse surface: cursor movement moves its
/// selection row, and a right press opens the context menu bound to the row
/// under the pointer. Both go through `handle_mouse_event` (the real
/// crossterm pipeline), so a routing regression is caught here.
#[tokio::test]
async fn cursor_moves_the_explorer_selection_and_right_click_opens_the_menu() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    let root = std::env::temp_dir().join("morpheus-explorer-menu-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("dir")).unwrap();
    std::fs::write(root.join("file.txt"), "").unwrap();

    let mut app = App::new(root.to_string_lossy().into_owned());
    app.set_test_size(80, 24);
    app.sidebar.open = true;
    app.left_panel = Mode::Explorer;
    app.file_explorer = Some(FileExplorerView::new(root.clone()));

    // Rows start below the header + separator (y = 2); `dir` sorts first,
    // so the file is the second row.
    app.handle_mouse_event(mouse(CKind::Moved, 3, 3)).unwrap();
    assert_eq!(
        app.file_explorer
            .as_ref()
            .and_then(FileExplorerView::selected_entry)
            .map(|entry| entry.path.clone()),
        Some(root.join("file.txt")),
        "hovering a row moves the explorer selection"
    );

    // A right press on a row opens the menu bound to that row.
    app.handle_mouse_event(mouse(CKind::Down(CBtn::Right), 3, 2))
        .unwrap();
    let menu = app
        .explorer_menu
        .as_ref()
        .expect("right click on a row opens the context menu");
    assert_eq!(menu.path, root.join("dir"));
    assert!(menu.is_dir);

    // A right press on empty panel space closes it.
    app.handle_mouse_event(mouse(CKind::Down(CBtn::Right), 3, 20))
        .unwrap();
    assert!(app.explorer_menu.is_none());

    std::fs::remove_dir_all(&root).unwrap();
}
