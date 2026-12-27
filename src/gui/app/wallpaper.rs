mod geometry;

use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc};

use gpui::{
    App, Bounds, Context, CursorStyle, EmptyView, Entity, FocusHandle, Global, KeyDownEvent,
    Modifiers, MouseButton, MouseMoveEvent, PathPromptOptions, Pixels, Point, RenderImage,
    ScrollHandle, Size, Subscription, Task, Window, canvas, deferred, div, fill, point, prelude::*,
    px, quad, relative, size,
};
use image::{DynamicImage, Frame, ImageDecoder, ImageReader, Limits};
use morpheus::{
    setup::{Appearance, DesktopWallpaper, Setup},
    wallpaper::{Request, parse_request},
};

use num_bigint::BigInt;

use self::geometry::{Drag, Preview, ResizeEdges, alignment, artwork_bounds, preview_frame};
use super::Desktop;
use crate::{
    component::{
        prompt::Prompt,
        spinner::spinner,
        tabs::HEADER_HEIGHT,
        toast::{Toast, ToastVariant},
    },
    theme::Theme,
    ui::{button, button_with_content},
};

const CENTER: [f32; 2] = [0.5, 0.5];
const FILL_CHAT: [f32; 2] = [1., 1.];
const COORDINATE_FIELDS: [&str; 2] = ["X (%)", "Y (%)"];

#[derive(Clone)]
pub(super) struct Wallpaper {
    settings: DesktopWallpaper,
    z_index: BigInt,
    image: Arc<RenderImage>,
}

impl Wallpaper {
    fn from_path(path: PathBuf, position: [f32; 2]) -> Result<Self, String> {
        if !path.is_file() {
            return Err(format!("{}: expected an image file", path.display()));
        }
        if path.to_str().is_none() {
            return Err("The image path is not valid UTF-8.".into());
        }
        let image = ImageReader::open(&path)
            .map_err(|error| error.to_string())
            .and_then(decode)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self {
            settings: DesktopWallpaper {
                path,
                position,
                dimensions: None,
                z_index: None,
            },
            z_index: BigInt::default(),
            image,
        })
    }

    fn restore(saved: DesktopWallpaper, index: usize) -> Option<Self> {
        let position = if saved.position.iter().all(|value| value.is_finite()) {
            saved.position.map(|value| value.clamp(0., 1.))
        } else {
            CENTER
        };
        let dimensions = saved
            .dimensions
            .filter(|values| values.iter().all(|value| value.is_finite() && *value > 0.))
            .map(|values| values.map(|value| value.min(1.)));
        let z_index = saved
            .z_index
            .as_deref()
            .and_then(z_index_value)
            .unwrap_or_else(|| BigInt::from(index));
        Self::from_path(saved.path, position)
            .map(|mut wallpaper| {
                wallpaper.settings.dimensions = dimensions;
                wallpaper.z_index = z_index;
                wallpaper
            })
            .inspect_err(|error| log::warn!("Could not restore wallpaper: {error}"))
            .ok()
    }

    fn saved_settings(&self) -> DesktopWallpaper {
        let mut settings = self.settings.clone();
        settings.z_index = Some(self.z_index.to_string());
        settings
    }

    fn bounds_in(&self, frame: Bounds<Pixels>) -> Bounds<Pixels> {
        let original = self.image.size(0);
        artwork_bounds(
            frame,
            size(px(original.width.0 as f32), px(original.height.0 as f32)),
            self.settings.position,
            self.settings.dimensions,
        )
    }

    fn place_for_composition(&mut self, index: usize, columns: usize, viewport: Size<Pixels>) {
        let viewport = if viewport.width > px(0.) && viewport.height > px(0.) {
            viewport
        } else {
            let original = self.image.size(0);
            size(px(original.width.0 as f32), px(original.height.0 as f32))
        };
        let frame = Bounds::new(point(px(0.), px(0.)), viewport);
        let cell = size(
            viewport.width / columns as f32,
            viewport.height / columns as f32,
        );
        let artwork = self.bounds_in(Bounds::new(
            point(
                cell.width * (index % columns) as f32,
                cell.height * (index / columns) as f32,
            ),
            cell,
        ));
        self.settings.position = alignment(frame, artwork, CENTER);
        self.settings.dimensions = Some([
            artwork.size.width / viewport.width,
            artwork.size.height / viewport.height,
        ]);
    }

    fn paint(&self, frame: Bounds<Pixels>, artwork: Bounds<Pixels>, window: &mut Window) {
        if let Err(error) = window.paint_image(
            frame,
            artwork,
            Default::default(),
            self.image.clone(),
            0,
            false,
        ) {
            log::debug!("Could not paint wallpaper: {error:#}");
        }
    }
}

pub(super) fn restore_wallpapers(appearance: &Appearance) -> Vec<Wallpaper> {
    let mut wallpapers: Vec<_> = appearance
        .desktop_wallpapers()
        .into_iter()
        .enumerate()
        .filter_map(|(index, saved)| Wallpaper::restore(saved, index))
        .collect();
    // A stable sort retains the saved paint order for ties.
    wallpapers.sort_by(|a, b| a.z_index.cmp(&b.z_index));
    wallpapers
}

pub(super) fn show_wallpapers(wallpapers: &[Wallpaper], cx: &mut App) {
    cx.set_global(ChatWallpaper(wallpapers.to_vec()));
}

fn decode(
    reader: ImageReader<impl std::io::BufRead + std::io::Seek>,
) -> Result<Arc<RenderImage>, String> {
    let mut reader = reader
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|error| error.to_string())?;
    let orientation = decoder.orientation().map_err(|error| error.to_string())?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|error| error.to_string())?;
    image.apply_orientation(orientation);
    if image.width().max(image.height()) > 2048 {
        image = image.thumbnail(2048, 2048);
    }
    let mut pixels = image.into_rgba8();
    // GPUI's render atlas expects BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new(vec![Frame::new(pixels)])))
}

struct ChatWallpaper(Vec<Wallpaper>);

impl Global for ChatWallpaper {}

pub(crate) struct WallpaperLayer {
    viewport: Rc<Cell<Size<Pixels>>>,
}

impl WallpaperLayer {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        cx.observe_global::<ChatWallpaper>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<Theme>(|_, cx| cx.notify()).detach();
        Self {
            viewport: Rc::default(),
        }
    }

    pub(crate) fn viewport(&self) -> Rc<Cell<Size<Pixels>>> {
        self.viewport.clone()
    }
}

impl Render for WallpaperLayer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wallpapers = cx
            .try_global::<ChatWallpaper>()
            .map_or_else(Vec::new, |state| state.0.clone());
        let viewport = self.viewport.clone();
        let theme = *crate::theme::current(cx);
        canvas(
            move |bounds, _, _| viewport.set(bounds.size),
            move |bounds, _, window, _| {
                if !wallpapers.is_empty() {
                    for wallpaper in &wallpapers {
                        wallpaper.paint(bounds, wallpaper.bounds_in(bounds), window);
                    }
                    // Fade the composed background once so overlapping images stay subdued.
                    window.paint_quad(fill(
                        bounds,
                        theme
                            .canvas
                            .opacity(1. - crate::theme::wallpaper_opacity(&theme)),
                    ));
                }
            },
        )
        .size_full()
    }
}

struct WallpaperField {
    input: Entity<Prompt>,
    text: String,
    _changes: Subscription,
}

impl WallpaperField {
    fn new(
        label: &'static str,
        text: String,
        cx: &mut Context<Desktop>,
        changed: impl Fn(&mut Desktop, Entity<Prompt>, &mut Context<Desktop>) + 'static,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut input = Prompt::field(label, text.clone(), false, cx);
            input.set_tab_focus(true);
            input
        });
        let changes = cx.observe(&input, changed);
        Self {
            input,
            text,
            _changes: changes,
        }
    }

    fn sync(&mut self, text: String, cx: &mut App) {
        if self.text != text {
            self.text.clone_from(&text);
            self.input.update(cx, |input, cx| input.set_text(text, cx));
        }
    }

    fn read_edit(&mut self, input: &Entity<Prompt>, cx: &App) -> bool {
        let text = input.read(cx).value();
        if *input != self.input || text == self.text {
            return false;
        }
        self.text = text.to_owned();
        true
    }
}

fn coordinate_text(value: f32) -> String {
    format!("{:.2}", value * 100.)
}

fn coordinate_value(text: &str) -> Option<f32> {
    let percent = text.trim().parse::<f32>().ok()?;
    (0. ..=100.).contains(&percent).then_some(percent / 100.)
}

fn valid_z_index(text: &str) -> bool {
    let text = text.trim();
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn z_index_value(text: &str) -> Option<BigInt> {
    if valid_z_index(text) {
        text.trim().parse().ok()
    } else {
        None
    }
}

fn reorder_wallpaper(wallpapers: &mut Vec<Wallpaper>, index: usize, z_index: BigInt) -> usize {
    let mut wallpaper = wallpapers.remove(index);
    wallpaper.z_index = z_index;
    let first = wallpapers.partition_point(|other| other.z_index < wallpaper.z_index);
    let end = wallpapers.partition_point(|other| other.z_index <= wallpaper.z_index);
    let target = index.clamp(first, end);
    wallpapers.insert(target, wallpaper);
    target
}

pub(super) struct Editor {
    draft: Vec<Wallpaper>,
    selected: usize,
    image_list_scroll: ScrollHandle,
    focus: FocusHandle,
    return_focus: Option<FocusHandle>,
    viewport: Rc<Cell<Size<Pixels>>>,
    preview_frame: Rc<Cell<Option<Bounds<Pixels>>>>,
    preview_focus: FocusHandle,
    drag: Option<Drag>,
    cursor: CursorStyle,
    coordinates: [WallpaperField; 2],
    z_index: WallpaperField,
    error: Option<String>,
    pending: Option<Task<()>>,
}

fn hit_wallpaper(
    wallpapers: &[Wallpaper],
    selected: usize,
    frame: Bounds<Pixels>,
    pointer: Point<Pixels>,
) -> Option<(usize, Option<ResizeEdges>)> {
    // Keep the active outline usable even where it crosses an image above it.
    if let Some(wallpaper) = wallpapers.get(selected)
        && let Some(edges) = ResizeEdges::at(wallpaper.bounds_in(frame), pointer)
    {
        return Some((selected, Some(edges)));
    }
    wallpapers
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, wallpaper)| {
            let bounds = wallpaper.bounds_in(frame);
            if let Some(edges) = ResizeEdges::at(bounds, pointer) {
                Some((index, Some(edges)))
            } else {
                bounds.contains(&pointer).then_some((index, None))
            }
        })
}

impl Editor {
    fn selected(&self) -> Option<&Wallpaper> {
        self.draft.get(self.selected)
    }

    fn hit(
        &self,
        frame: Bounds<Pixels>,
        pointer: Point<Pixels>,
    ) -> Option<(usize, Option<ResizeEdges>)> {
        hit_wallpaper(&self.draft, self.selected, frame, pointer)
    }

    fn select(&mut self, index: usize, cx: &mut App) {
        let Some(wallpaper) = self.draft.get(index) else {
            return;
        };
        self.selected = index;
        self.drag = None;
        for (field, position) in self.coordinates.iter_mut().zip(wallpaper.settings.position) {
            field.sync(coordinate_text(position), cx);
        }
        self.z_index.sync(wallpaper.z_index.to_string(), cx);
        self.scroll_to_selected();
    }

    fn scroll_to_selected(&self) {
        self.image_list_scroll
            .scroll_to_item(self.draft.len() - 1 - self.selected);
    }

    fn publish(&mut self, cx: &mut Context<Desktop>) {
        show_wallpapers(&self.draft, cx);
        self.error = None;
        cx.notify();
    }

    fn update_selected(
        &mut self,
        cx: &mut Context<Desktop>,
        edit: impl FnOnce(&mut DesktopWallpaper),
    ) {
        if self.pending.is_some() {
            return;
        }
        let Some(wallpaper) = self.draft.get_mut(self.selected) else {
            return;
        };
        let before = wallpaper.settings.clone();
        edit(&mut wallpaper.settings);
        if wallpaper.settings != before {
            for (field, position) in self.coordinates.iter_mut().zip(wallpaper.settings.position) {
                field.sync(coordinate_text(position), cx);
            }
            self.publish(cx);
        }
    }
}

#[derive(Clone, Copy)]
enum LoadMode {
    Add,
    Replace { position: Option<[f32; 2]> },
}

struct WallpaperDrag;

impl Desktop {
    pub(super) fn run_wallpaper(
        &mut self,
        args: &str,
        base: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if args.is_empty() {
            self.open_wallpaper(window, cx);
            return;
        }
        match parse_request(args, &base) {
            Ok(Request::Default | Request::Off) => self.save_wallpapers(Vec::new(), window, cx),
            Ok(Request::Load { path, offset }) => {
                self.open_wallpaper(window, cx);
                let position = offset
                    .map(|(x, y)| [x, y].map(|value| (0.5 + value as f32 / 100.).clamp(0., 1.)));
                self.load_wallpapers(
                    async move { Ok(vec![path]) },
                    LoadMode::Replace { position },
                    window,
                    cx,
                );
            }
            Err(error) => self.toast_active(
                Toast::new(error, ToastVariant::Error).title("Wallpaper"),
                cx,
            ),
        }
    }

    fn open_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wallpaper_editor.is_some() {
            return;
        }
        self.close_route(window, cx);
        self.close_dialog(window, cx);
        self.explorer_menu = None;
        let focus = cx.focus_handle();
        let return_focus = window.focused(cx);
        focus.focus(window, cx);
        let selected = self.wallpapers.len().saturating_sub(1);
        let selected_wallpaper = self.wallpapers.get(selected);
        let position = selected_wallpaper.map_or(CENTER, |wallpaper| wallpaper.settings.position);
        let z_index = selected_wallpaper
            .map_or_else(|| "0".into(), |wallpaper| wallpaper.z_index.to_string());
        let viewport = self.chats[self.active]
            .read(cx)
            .wallpaper_viewport(cx)
            .unwrap_or_default();
        self.wallpaper_editor = Some(Editor {
            draft: self.wallpapers.clone(),
            selected,
            image_list_scroll: ScrollHandle::new(),
            focus,
            return_focus,
            viewport,
            preview_frame: Rc::default(),
            preview_focus: cx.focus_handle().tab_stop(true),
            drag: None,
            cursor: CursorStyle::Crosshair,
            coordinates: std::array::from_fn(|axis| {
                WallpaperField::new(
                    COORDINATE_FIELDS[axis],
                    coordinate_text(position[axis]),
                    cx,
                    move |desktop, field, cx| desktop.wallpaper_coordinate_changed(axis, field, cx),
                )
            }),
            z_index: WallpaperField::new("Z-index", z_index, cx, Self::wallpaper_z_index_changed),
            pending: None,
            error: None,
        });
        cx.notify();
    }

    pub(super) fn close_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.wallpaper_editor.take() else {
            return false;
        };
        show_wallpapers(&self.wallpapers, cx);
        if let Some(focus) = editor.return_focus {
            focus.focus(window, cx);
        } else {
            self.chats[self.active]
                .read(cx)
                .prompt_focus_handle(cx)
                .focus(window, cx);
        }
        cx.notify();
        true
    }

    fn save_wallpapers(
        &mut self,
        draft: Vec<Wallpaper>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut setup = Setup::load();
        setup
            .appearance
            .set_desktop_wallpapers(draft.iter().map(Wallpaper::saved_settings).collect());
        if !setup.save() {
            let error = "Could not save wallpaper settings.";
            if let Some(editor) = &mut self.wallpaper_editor {
                editor.error = Some(error.into());
                cx.notify();
            } else {
                self.toast_active(
                    Toast::new(error, ToastVariant::Error).title("Wallpaper"),
                    cx,
                );
            }
            return;
        }
        self.wallpapers = draft;
        if !self.close_wallpaper(window, cx) {
            show_wallpapers(&self.wallpapers, cx);
        }
    }

    fn load_wallpapers(
        &mut self,
        paths: impl Future<Output = Result<Vec<PathBuf>, String>> + 'static,
        mode: LoadMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.wallpaper_editor else {
            return;
        };
        editor.error = None;
        editor.focus.focus(window, cx);
        editor.pending = Some(cx.spawn_in(window, async move |desktop, cx| {
            let result = match paths.await {
                Ok(paths) if !paths.is_empty() => {
                    cx.background_executor()
                        .spawn(async move {
                            let mut images = Vec::new();
                            let mut errors = Vec::new();
                            for path in paths {
                                match Wallpaper::from_path(path, CENTER) {
                                    Ok(image) => images.push(image),
                                    Err(error) => errors.push(error),
                                }
                            }
                            (images, errors)
                        })
                        .await
                }
                Ok(_) => (Vec::new(), Vec::new()),
                Err(error) => (Vec::new(), vec![error]),
            };

            let _ = desktop.update_in(cx, |this, window, cx| {
                let Some(editor) = &mut this.wallpaper_editor else {
                    return;
                };
                editor.pending = None;
                let (mut images, errors) = result;
                if !images.is_empty() {
                    match mode {
                        LoadMode::Add => {
                            let first = editor.draft.len();
                            let viewport = editor.viewport.get();
                            if first == 0 && images.len() == 1 {
                                images[0].settings.dimensions = Some(FILL_CHAT);
                            } else {
                                let columns = ((first + images.len() - 1).isqrt() + 1).max(2);
                                for (index, image) in images.iter_mut().enumerate() {
                                    image.place_for_composition(first + index, columns, viewport);
                                }
                            }
                            let mut next = editor
                                .draft
                                .last()
                                .map_or_else(BigInt::default, |wallpaper| &wallpaper.z_index + 1);
                            for image in &mut images {
                                image.z_index.clone_from(&next);
                                next += 1;
                            }
                            editor.draft.extend(images);
                            editor.select(first, cx);
                            editor.publish(cx);
                        }
                        LoadMode::Replace { position } => {
                            let settings = &mut images[0].settings;
                            settings.position = position.unwrap_or(CENTER);
                            settings.dimensions = position.is_none().then_some(FILL_CHAT);
                            editor.draft = images;
                            editor.select(0, cx);
                            editor.publish(cx);
                            let draft = editor.draft.clone();
                            this.save_wallpapers(draft, window, cx);
                            return;
                        }
                    }
                }
                if !errors.is_empty() {
                    editor.error = Some(errors.join("\n"));
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_wallpapers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Choose wallpaper images".into()),
        });
        self.load_wallpapers(
            async move {
                files
                    .await
                    .map_err(|error| error.to_string())?
                    .map(Option::unwrap_or_default)
                    .map_err(|error| error.to_string())
            },
            LoadMode::Add,
            window,
            cx,
        );
    }

    fn remove_wallpaper(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.wallpaper_editor
            && editor.selected().is_some()
        {
            editor.draft.remove(editor.selected);
            editor.drag = None;
            editor.select(
                editor.selected.min(editor.draft.len().saturating_sub(1)),
                cx,
            );
            editor.publish(cx);
        }
    }

    fn move_wallpaper_layer(&mut self, step: isize, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.wallpaper_editor
            && let Some(target) = editor.selected.checked_add_signed(step)
            && target < editor.draft.len()
        {
            // Match the neighbor's index and use the paint order to step within the tie.
            editor.draft[editor.selected].z_index = editor.draft[target].z_index.clone();
            editor.draft.swap(editor.selected, target);
            editor.select(target, cx);
            editor.publish(cx);
        }
    }

    fn position_wallpaper(&mut self, position: [f32; 2], cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.wallpaper_editor {
            editor.update_selected(cx, |settings| settings.position = position);
        }
    }

    fn wallpaper_coordinate_changed(
        &mut self,
        axis: usize,
        input: Entity<Prompt>,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = &mut self.wallpaper_editor else {
            return;
        };
        let field = &mut editor.coordinates[axis];
        if !field.read_edit(&input, cx) {
            return;
        }
        if let Some(value) = coordinate_value(&field.text)
            && let Some(wallpaper) = editor.draft.get_mut(editor.selected)
            && value != wallpaper.settings.position[axis]
        {
            wallpaper.settings.position[axis] = value;
            editor.error = None;
            show_wallpapers(&editor.draft, cx);
        }
        cx.notify();
    }

    fn wallpaper_z_index_changed(&mut self, input: Entity<Prompt>, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.wallpaper_editor else {
            return;
        };
        if !editor.z_index.read_edit(&input, cx) {
            return;
        }
        if let Some(z_index) = z_index_value(&editor.z_index.text)
            && let Some(wallpaper) = editor.selected()
            && z_index != wallpaper.z_index
        {
            editor.selected = reorder_wallpaper(&mut editor.draft, editor.selected, z_index);
            editor.drag = None;
            editor.scroll_to_selected();
            editor.publish(cx);
        } else {
            cx.notify();
        }
    }

    fn wallpaper_preview_hover(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.wallpaper_editor
            && let Some(frame) = editor.preview_frame.get()
        {
            let cursor = match editor.hit(frame, pointer) {
                Some((_, Some(edges))) => edges.cursor(),
                Some((_, None)) => CursorStyle::OpenHand,
                None => CursorStyle::Crosshair,
            };
            if editor.cursor != cursor {
                editor.cursor = cursor;
                cx.notify();
            }
        }
    }

    fn start_wallpaper_drag(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.wallpaper_editor else {
            return;
        };
        editor.drag = None;
        if editor.pending.is_some() {
            return;
        }
        let Some(frame) = editor.preview_frame.get() else {
            return;
        };
        if frame.size.width <= px(0.) || frame.size.height <= px(0.) {
            return;
        }
        let hit = editor.hit(frame, pointer);
        let (index, edges) = match hit {
            Some(hit) => hit,
            None if frame.contains(&pointer) && editor.selected().is_some() => {
                (editor.selected, None)
            }
            None => return,
        };
        if index != editor.selected {
            editor.select(index, cx);
            cx.notify();
        }
        let Some(wallpaper) = editor.selected() else {
            return;
        };
        let artwork = wallpaper.bounds_in(frame);
        let move_to_pointer = hit.is_none();
        editor.drag = Some(Drag {
            preview: Preview { frame, artwork },
            pointer: if move_to_pointer {
                artwork.center()
            } else {
                pointer
            },
            edges,
        });
        if move_to_pointer {
            self.drag_wallpaper(pointer, cx);
        }
    }

    fn drag_wallpaper(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(editor) = &mut self.wallpaper_editor
            && let Some(drag) = &editor.drag
        {
            let frame = drag.preview.frame;
            let artwork = drag.bounds_at(pointer);
            let resized = drag.edges.is_some();
            editor.update_selected(cx, |settings| {
                settings.position = alignment(frame, artwork, settings.position);
                if resized {
                    settings.dimensions = Some([
                        artwork.size.width / frame.size.width,
                        artwork.size.height / frame.size.height,
                    ]);
                }
            });
        }
    }

    fn wallpaper_preview(
        &self,
        editor: &Editor,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let images = editor.draft.clone();
        let selected = editor.selected;
        let viewport = editor.viewport.clone();
        let measured = editor.preview_frame.clone();
        let focus = editor.preview_focus.clone();
        let preview = canvas(
            move |bounds, _, _| {
                let frame = preview_frame(bounds, viewport.get());
                measured.set(Some(frame));
                frame
            },
            move |_, frame, window, _| {
                if frame.size.width <= px(0.) || frame.size.height <= px(0.) {
                    return;
                }
                window.paint_quad(fill(frame, theme.canvas));
                for wallpaper in &images {
                    wallpaper.paint(frame, wallpaper.bounds_in(frame), window);
                }

                window.paint_quad(quad(
                    frame,
                    px(0.),
                    gpui::transparent_black(),
                    px(1.),
                    theme.border,
                    Default::default(),
                ));
                if let Some(wallpaper) = images.get(selected) {
                    let artwork = wallpaper.bounds_in(frame);
                    let highlighted = if window.last_input_was_keyboard() {
                        focus.is_focused(window)
                    } else {
                        window.is_window_hovered()
                            && ResizeEdges::at(artwork, window.mouse_position()).is_some()
                    };
                    let stroke = if highlighted {
                        theme.info
                    } else {
                        theme.text.opacity(0.75)
                    };
                    window.paint_quad(quad(
                        artwork,
                        px(0.),
                        gpui::transparent_black(),
                        px(1.),
                        stroke,
                        Default::default(),
                    ));
                }
            },
        )
        .size_full();

        div()
            .id("wallpaper-position")
            .w_full()
            .h(px(148.))
            .flex_shrink_0()
            .overflow_hidden()
            .child(preview)
            .track_focus(&editor.preview_focus)
            .cursor(editor.cursor)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !hovered
                    && let Some(editor) = &mut this.wallpaper_editor
                    && editor.cursor != CursorStyle::Crosshair
                {
                    editor.cursor = CursorStyle::Crosshair;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                this.wallpaper_preview_hover(event.position, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    this.start_wallpaper_drag(event.position, cx);
                }),
            )
            .on_drag(WallpaperDrag, |_, _, _, cx| cx.new(|_| EmptyView))
            .on_drag_move::<WallpaperDrag>(cx.listener(
                |this, event: &gpui::DragMoveEvent<WallpaperDrag>, _, cx| {
                    this.drag_wallpaper(event.event.position, cx);
                },
            ))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.modifiers != Modifiers::none() {
                    return;
                }
                let Some(wallpaper) = this.wallpaper_editor.as_ref().and_then(Editor::selected)
                else {
                    return;
                };
                let [x, y] = wallpaper.settings.position;
                let position = match event.keystroke.key.as_str() {
                    "left" => [x - 0.05, y],
                    "right" => [x + 0.05, y],
                    "up" => [x, y - 0.05],
                    "down" => [x, y + 0.05],
                    "home" => CENTER,
                    _ => return,
                };
                this.position_wallpaper(position.map(|value| value.clamp(0., 1.)), cx);
                cx.stop_propagation();
            }))
    }

    fn wallpaper_image_list(
        &self,
        editor: &Editor,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = *theme;
        div()
            .id("wallpaper-images")
            .flex()
            .flex_col()
            .gap(px(3.))
            .max_h(px(96.))
            .overflow_y_scroll()
            .track_scroll(&editor.image_list_scroll)
            .children(
                editor
                    .draft
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, wallpaper)| {
                        let path = &wallpaper.settings.path;
                        let label = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned();
                        let full_path = path.display().to_string();
                        button_with_content(
                            &theme,
                            ("wallpaper-image", index),
                            div()
                                .flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(div().min_w_0().truncate().child(label))
                                .child(
                                    div()
                                        .max_w(relative(0.38))
                                        .truncate()
                                        .text_color(theme.muted)
                                        .child(wallpaper.z_index.to_string()),
                                ),
                        )
                        .text_left()
                        .tooltip(move |_, cx| {
                            crate::left_panel::tooltip(theme, full_path.clone(), cx)
                        })
                        .when(editor.selected == index, |button| button.bg(theme.selected))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(editor) = &mut this.wallpaper_editor {
                                editor.select(index, cx);
                                cx.notify();
                            }
                        }))
                    }),
            )
    }

    pub(super) fn wallpaper_overlay(
        &self,
        theme: Theme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let editor = self.wallpaper_editor.as_ref()?;
        let pending = editor.pending.is_some();
        let has_images = !editor.draft.is_empty();
        let changed = editor.draft.len() != self.wallpapers.len()
            || editor
                .draft
                .iter()
                .zip(&self.wallpapers)
                .any(|(draft, saved)| {
                    draft.settings != saved.settings || !Arc::ptr_eq(&draft.image, &saved.image)
                });
        let dismiss = cx.listener(
            |this: &mut Self, _, window: &mut Window, cx: &mut Context<Self>| {
                this.close_wallpaper(window, cx);
            },
        );
        let preview = has_images.then(|| self.wallpaper_preview(editor, theme, cx));
        let invalid_coordinates = editor
            .coordinates
            .iter()
            .any(|field| coordinate_value(&field.text).is_none());
        let invalid_z_index = !valid_z_index(&editor.z_index.text);

        let panel = div()
            .id("wallpaper-editor")
            .track_focus(&editor.focus)
            .tab_group()
            .on_key_down(crate::routes::handle_tab)
            .flex()
            .flex_col()
            .w(px(332.))
            .max_w_full()
            .max_h_full()
            .overflow_y_scroll()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(10.))
            .border_1()
            .border_color(theme.menu_border)
            .bg(theme.menu)
            .shadow_md()
            .on_mouse_down_out(dismiss)
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Wallpaper"),
            )
            .children(preview)
            .children(
                (editor.draft.len() > 1 && !pending)
                    .then(|| self.wallpaper_image_list(editor, &theme, cx)),
            )
            .children((has_images && !pending).then(|| {
                div().flex().gap(px(8.)).children(
                    COORDINATE_FIELDS
                        .into_iter()
                        .zip(&editor.coordinates)
                        .map(|(label, field)| {
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(theme.muted)
                                        .child(label),
                                )
                                .child(field.input.clone())
                        }),
                )
            }))
            .children((has_images && !pending).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child("Z-index"),
                    )
                    .child(editor.z_index.input.clone())
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(if invalid_z_index {
                                theme.error
                            } else {
                                theme.muted
                            })
                            .child(if invalid_z_index {
                                "Enter a whole number for Z-index."
                            } else {
                                "Higher values draw in front. Ties follow the layer order."
                            }),
                    )
            }))
            .children(pending.then(|| spinner(theme.muted, 20.)))
            .children((!has_images && !pending).then(|| {
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child("No wallpaper selected.")
            }))
            .children((has_images && !pending).then(|| {
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child(if invalid_coordinates {
                        "Enter coordinates between 0 and 100."
                    } else {
                        "Drag the image to move it or pull an edge to resize."
                    })
            }))
            .children(editor.error.as_ref().map(|error| {
                div()
                    .text_size(px(12.))
                    .text_color(theme.error)
                    .child(error.clone())
            }))
            .child(div().flex().gap(px(4.)).flex_wrap().when(!pending, |row| {
                row.child(button(&theme, "wallpaper-file", "Add images").on_click(
                    cx.listener(|this, _, window, cx| this.choose_wallpapers(window, cx)),
                ))
                .when(has_images, |row| {
                    row.child(
                        button(&theme, "wallpaper-remove", "Remove")
                            .on_click(cx.listener(|this, _, _, cx| this.remove_wallpaper(cx))),
                    )
                    .child(button(&theme, "wallpaper-center", "Center").on_click(
                        cx.listener(|this, _, _, cx| this.position_wallpaper(CENTER, cx)),
                    ))
                    .child(
                        button(&theme, "wallpaper-fill", "Fill chat").on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(editor) = &mut this.wallpaper_editor {
                                    editor.update_selected(cx, |settings| {
                                        settings.dimensions = Some(FILL_CHAT)
                                    });
                                }
                            },
                        )),
                    )
                })
                .when(editor.draft.len() > 1, |row| {
                    row.when(editor.selected + 1 < editor.draft.len(), |row| {
                        row.child(
                            button(&theme, "wallpaper-forward", "Bring forward").on_click(
                                cx.listener(|this, _, _, cx| this.move_wallpaper_layer(1, cx)),
                            ),
                        )
                    })
                    .when(editor.selected > 0, |row| {
                        row.child(
                            button(&theme, "wallpaper-backward", "Send backward").on_click(
                                cx.listener(|this, _, _, cx| this.move_wallpaper_layer(-1, cx)),
                            ),
                        )
                    })
                })
            }))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        button(&theme, "wallpaper-cancel", "Cancel").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.close_wallpaper(window, cx);
                            },
                        )),
                    )
                    .when(
                        !pending
                            && changed
                            && (!has_images || (!invalid_coordinates && !invalid_z_index)),
                        |row| {
                            row.child(
                                button(&theme, "wallpaper-apply", "Apply")
                                    .bg(theme.action)
                                    .text_color(theme.action_text)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if let Some(editor) = &this.wallpaper_editor {
                                            this.save_wallpapers(editor.draft.clone(), window, cx);
                                        }
                                    })),
                            )
                        },
                    ),
            );

        Some(
            deferred(
                div()
                    .id("wallpaper-overlay")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .flex()
                    .justify_end()
                    .items_start()
                    .p(px(12.))
                    .pt(HEADER_HEIGHT + px(8.))
                    .child(panel),
            )
            .with_priority(1),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinate_input_accepts_decimal_percentages_and_rejects_invalid_values() {
        assert_eq!(coordinate_value(" 37.5 "), Some(0.375));
        assert_eq!(coordinate_value("0"), Some(0.));
        assert_eq!(coordinate_value("100"), Some(1.));
        for invalid in ["", "-", "-1", "100.01", "NaN", "inf"] {
            assert_eq!(coordinate_value(invalid), None);
        }
    }

    #[test]
    fn wallpaper_starts_empty_for_default_and_terminal_only_preferences() {
        for config in [
            r#"{}"#,
            r#"{"wallpaper":"","wallpaper_position":[0.0,1.0]}"#,
            r#"{"wallpaper":"/tmp/terminal.png"}"#,
            r#"{"wallpaper":"default"}"#,
            r#"{"wallpaper":"off"}"#,
        ] {
            let appearance: Appearance = serde_json::from_str(config).unwrap();
            assert!(appearance.desktop_wallpapers().is_empty());
            assert!(restore_wallpapers(&appearance).is_empty());
        }
    }

    #[test]
    fn wallpaper_restores_explicit_selection_and_drops_missing_images() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wallpaper.png");
        image::RgbImage::new(2, 2).save(&path).unwrap();
        let mut appearance: Appearance = serde_json::from_value(serde_json::json!({
            "wallpaper": path,
            "wallpaper_position": [0.75, 0.25]
        }))
        .unwrap();
        let wallpaper = restore_wallpapers(&appearance).pop().unwrap();
        assert_eq!(wallpaper.settings.path, path);
        assert_eq!(wallpaper.settings.position, [0.75, 0.25]);

        assert_eq!(wallpaper.settings.dimensions, None);
        let mut settings = wallpaper.settings;
        settings.dimensions = Some([0.8, 0.6]);
        appearance.set_desktop_wallpapers(vec![settings.clone()]);
        let restored: Appearance =
            serde_json::from_value(serde_json::to_value(&appearance).unwrap()).unwrap();
        assert_eq!(
            restore_wallpapers(&restored).pop().unwrap().settings,
            settings
        );

        std::fs::remove_file(&path).unwrap();
        assert!(restore_wallpapers(&restored).is_empty());
        appearance.set_desktop_wallpapers(Vec::new());
        assert!(appearance.desktop_wallpapers().is_empty());
        assert_eq!(PathBuf::from(appearance.wallpaper), path);
    }

    #[test]
    fn wallpaper_collection_restores_in_layer_order_and_skips_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        let back = dir.path().join("back.png");
        let front = dir.path().join("front.png");
        image::RgbImage::new(8, 4).save(&back).unwrap();
        image::RgbImage::new(4, 8).save(&front).unwrap();

        let mut appearance: Appearance = serde_json::from_value(serde_json::json!({
            "desktop_wallpaper": { "path": &back, "position": [0.3, 0.7] }
        }))
        .unwrap();
        let back = restore_wallpapers(&appearance).pop().unwrap().settings;
        let front = DesktopWallpaper {
            path: front,
            position: [0.8, 0.2],
            dimensions: Some([0.3, 0.5]),
            z_index: None,
        };
        let missing = DesktopWallpaper {
            path: dir.path().join("missing.png"),
            ..back.clone()
        };
        appearance.set_desktop_wallpapers(vec![back.clone(), missing, front.clone()]);
        let saved = serde_json::to_value(&appearance).unwrap();
        assert!(saved.get("desktop_wallpaper").is_none());
        let restored: Appearance = serde_json::from_value(saved).unwrap();
        let visible: Vec<_> = restore_wallpapers(&restored)
            .into_iter()
            .map(|wallpaper| wallpaper.settings)
            .collect();
        assert_eq!(visible, [back, front]);
    }

    #[test]
    fn layer_index_accepts_signed_integers_without_a_fixed_size() {
        let positive = "12345678901234567890123456789012345678901234567890";
        let negative = format!("-{positive}");
        assert_eq!(z_index_value(positive).unwrap().to_string(), positive);
        assert_eq!(z_index_value(&negative).unwrap().to_string(), negative);
        assert_eq!(z_index_value("  +0042 ").unwrap(), BigInt::from(42));
        for text in ["", "-", "1.5", "10e2", "1_000", "--4"] {
            assert!(z_index_value(text).is_none());
        }
    }

    #[test]
    fn layers_restore_by_numeric_index_and_keep_saved_order_for_ties() {
        let dir = tempfile::tempdir().unwrap();
        let paths: Vec<_> = ["first.png", "behind.png", "second.png"]
            .into_iter()
            .map(|name| {
                let path = dir.path().join(name);
                image::RgbImage::new(8, 8).save(&path).unwrap();
                path
            })
            .collect();
        let indexes = ["20", "-1234567890123456789012345678901234567890", "20"];
        let mut appearance = Appearance::default();
        appearance.set_desktop_wallpapers(
            paths
                .iter()
                .zip(indexes)
                .map(|(path, index)| DesktopWallpaper {
                    path: path.clone(),
                    position: CENTER,
                    dimensions: Some(FILL_CHAT),
                    z_index: Some(index.into()),
                })
                .collect(),
        );

        let mut layers = restore_wallpapers(&appearance);
        assert_eq!(layers[0].settings.path, paths[1]);
        assert_eq!(layers[1].settings.path, paths[0]);
        assert_eq!(layers[2].settings.path, paths[2]);

        let index = "1234567890123456789012345678901234567890";
        let selected = reorder_wallpaper(&mut layers, 0, z_index_value(index).unwrap());
        assert_eq!(selected, 2);
        assert_eq!(layers[selected].settings.path, paths[1]);
        assert_eq!(
            layers[selected].saved_settings().z_index.as_deref(),
            Some(index)
        );
        assert_eq!(layers[0].settings.path, paths[0]);
        assert_eq!(layers[1].settings.path, paths[2]);

        let frame = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        assert_eq!(
            hit_wallpaper(&layers, 0, frame, frame.center()).unwrap().0,
            selected
        );

        let saved: Vec<_> = layers.iter().map(Wallpaper::saved_settings).collect();
        appearance.set_desktop_wallpapers(saved.clone());
        let json = serde_json::to_string(&appearance).unwrap();
        let reloaded = restore_wallpapers(&serde_json::from_str(&json).unwrap());
        assert_eq!(
            reloaded
                .iter()
                .map(Wallpaper::saved_settings)
                .collect::<Vec<_>>(),
            saved
        );
    }

    #[test]
    fn layers_hit_the_top_image_but_keep_the_selected_outline_resizable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        image::RgbImage::new(8, 8).save(&path).unwrap();

        let frame = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.)));
        let mut back = Wallpaper::from_path(path, CENTER).unwrap();
        back.settings.dimensions = Some([0.5, 0.5]);
        let mut front = back.clone();
        front.settings.dimensions = Some(FILL_CHAT);
        let images = [back, front];
        let hit = hit_wallpaper(&images, 0, frame, frame.center()).unwrap();
        assert_eq!(hit.0, 1);
        assert!(hit.1.is_none());
        let active_edge = point(px(50.), px(50.));
        let hit = hit_wallpaper(&images, 0, frame, active_edge).unwrap();
        assert_eq!(hit.0, 0);
        assert!(hit.1.is_some());
    }
}
