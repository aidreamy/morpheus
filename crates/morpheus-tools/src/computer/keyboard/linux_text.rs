use x11rb::{
    connection::Connection,
    protocol::{
        xkb::{ConnectionExt as _, ID},
        xproto::{ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};
use xkbcommon::xkb;

pub(super) enum TextPlan<'a> {
    X11(X11Text),
    Wayland(&'a str),
}

pub(super) fn prepare(text: &str) -> Result<TextPlan<'_>, String> {
    if let Some(ch) = text.chars().find(|ch| ch.is_control()) {
        return Err(unsupported(ch));
    }
    if uses_wayland() {
        validate_wayland_text(text)?;
        Ok(TextPlan::Wayland(text))
    } else {
        prepare_x11(text).map(TextPlan::X11)
    }
}

impl TextPlan<'_> {
    pub(super) fn send(self, sim: &xa11y::InputSim) -> Result<(), String> {
        match self {
            Self::X11(plan) => plan.send(),
            Self::Wayland(text) => sim
                .keyboard()
                .type_text(text)
                .map_err(|error| error.to_string()),
        }
    }
}

pub(in crate::computer) fn uses_wayland() -> bool {
    let backend = std::env::var("XA11Y_LINUX_INPUT_BACKEND")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let x11 = std::env::var_os("DISPLAY").is_some();
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    match backend.as_str() {
        "x11" => false,
        "wayland" | "uinput" => true,
        _ => {
            let session = std::env::var("XDG_SESSION_TYPE")
                .unwrap_or_default()
                .to_ascii_lowercase();
            (session != "x11" || !x11) && (wayland || !x11)
        }
    }
}

fn validate_wayland_text(text: &str) -> Result<(), String> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap =
        xkb::Keymap::new_from_names(&context, "", "", "", "", None, xkb::KEYMAP_COMPILE_NO_FLAGS)
            .ok_or("could not verify the Wayland keyboard map")?;
    // Match the levels and Unicode keysyms accepted by xa11y's uinput backend.
    let mut supported = std::collections::HashSet::new();
    let min: u32 = keymap.min_keycode().into();
    let max: u32 = keymap.max_keycode().into();
    for code in min.max(8)..=max {
        for level in 0..2 {
            supported.extend(
                keymap
                    .key_get_syms_by_level(xkb::Keycode::new(code), 0, level)
                    .iter()
                    .map(|sym| sym.raw()),
            );
        }
    }
    for ch in text.chars() {
        let sym = if ch.is_ascii_graphic() || ch == ' ' {
            ch as u32
        } else {
            0x0100_0000 | ch as u32
        };
        if !supported.contains(&sym) {
            return Err(unsupported(ch));
        }
    }
    Ok(())
}

pub(super) struct X11Text {
    conn: RustConnection,
    root: u32,
    plan: Vec<(u8, Option<u8>)>,
}

fn prepare_x11(text: &str) -> Result<X11Text, String> {
    let (conn, screen) = RustConnection::connect(None).map_err(read_error)?;
    let setup = conn.setup();
    let root = setup.roots[screen].root;
    let supported = conn
        .xkb_use_extension(1, 0)
        .map_err(read_error)?
        .reply()
        .map_err(read_error)?;
    if !supported.supported {
        return Err("the X server cannot verify the current keyboard layout".into());
    }
    let state = conn
        .xkb_get_state(ID::USE_CORE_KBD.into())
        .map_err(read_error)?
        .reply()
        .map_err(read_error)?;
    if u8::from(state.group) != 0 || u16::from(state.mods) & 0b1110_1111 != 0 {
        return Err(
            "release keyboard modifiers and use the primary X11 layout before typing".into(),
        );
    }
    let min = setup.min_keycode;
    let count = setup
        .max_keycode
        .checked_sub(min)
        .and_then(|count| count.checked_add(1))
        .ok_or("invalid X11 keycode range")?;
    let map = conn
        .get_keyboard_mapping(min, count)
        .map_err(read_error)?
        .reply()
        .map_err(read_error)?;
    let stride = usize::from(map.keysyms_per_keycode);
    let lookup = |sym| keycode(min, stride, &map.keysyms, sym);
    let mut plan = Vec::new();
    for ch in text.chars() {
        let sym = xkb::utf32_to_keysym(ch as u32).raw();
        let (code, shifted) = lookup(sym)
            .or_else(|| lookup(0x0100_0000 | ch as u32))
            .ok_or_else(|| unsupported(ch))?;
        let shift = shifted
            .then(|| lookup(xkb::keysyms::KEY_Shift_L).map(|(key, _)| key))
            .flatten();
        if shifted && shift.is_none() {
            return Err("the current keyboard layout has no Shift key".into());
        }
        plan.push((code, shift));
    }

    Ok(X11Text { conn, root, plan })
}

impl X11Text {
    fn send(self) -> Result<(), String> {
        let send = |event, code| -> Result<(), String> {
            self.conn
                .xtest_fake_input(event, code, 0, self.root, 0, 0, 0)
                .map_err(dispatch_error)?
                .check()
                .map_err(dispatch_error)
        };
        for (code, shift) in self.plan {
            if let Some(shift) = shift {
                send(KEY_PRESS_EVENT, shift)?;
            }
            let stroke = send(KEY_PRESS_EVENT, code).and_then(|()| send(KEY_RELEASE_EVENT, code));
            if stroke.is_err() {
                let _ = send(KEY_RELEASE_EVENT, code);
            }
            if let Some(shift) = shift {
                let release = send(KEY_RELEASE_EVENT, shift);
                stroke.and(release)?;
            } else {
                stroke?;
            }
        }
        Ok(())
    }
}

fn keycode(min: u8, stride: usize, keys: &[u32], sym: u32) -> Option<(u8, bool)> {
    if sym == 0 || stride == 0 {
        return None;
    }
    keys.chunks(stride).enumerate().find_map(|(index, row)| {
        let index = u8::try_from(index).ok()?;
        let code = min.checked_add(index)?;
        row.iter()
            .take(2)
            .position(|&key| key == sym)
            .map(|level| (code, level == 1))
    })
}

fn unsupported(ch: char) -> String {
    format!(
        "the current keyboard layout cannot type U+{:04X}. Use semantic set_value for editable fields.",
        ch as u32
    )
}

fn read_error(error: impl std::fmt::Display) -> String {
    format!("verify the X11 keyboard layout: {error}")
}

fn dispatch_error(error: impl std::fmt::Display) -> String {
    format!("send X11 keyboard event: {error}")
}
