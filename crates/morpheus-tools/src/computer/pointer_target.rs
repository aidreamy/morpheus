//! Verify the native receiver of an observed desktop point before input.

use xa11y::{Element, Point};

const UNVERIFIABLE: &str =
    "The native window at this point could not be verified. Use a semantic action when available.";

#[derive(Clone, Copy)]
pub(super) enum PointSource {
    Element,
    Image,
}

pub(super) fn verify(window: &Element, point: Point, source: PointSource) -> Result<(), String> {
    match owns_point(window, point, source) {
        Some(true) => Ok(()),
        Some(false) => Err("The point does not belong to the visible observed window.".into()),
        None => Err(UNVERIFIABLE.into()),
    }
}

#[cfg(not(target_os = "linux"))]
fn owns_point(_window: &Element, _point: Point, _source: PointSource) -> Option<bool> {
    None
}

#[cfg(target_os = "linux")]
fn owns_point(window: &Element, point: Point, source: PointSource) -> Option<bool> {
    use x11rb::{
        connection::Connection,
        protocol::xproto::{Atom, AtomEnum, ConnectionExt},
    };

    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("XDG_SESSION_TYPE").is_some_and(|value| value == "wayland")
    {
        return None;
    }

    let pid = window.pid?;
    let name = window
        .raw
        .get("atspi_name")
        .and_then(|value| value.as_str())
        .or(window.name.as_deref())?
        .as_bytes();
    let bounds = window.bounds?;
    // X11 capture and input use the same logical-to-physical scale.
    let scale = f64::from(
        xa11y::screenshot_region(xa11y::Rect {
            x: point.x,
            y: point.y,
            width: 1,
            height: 1,
        })
        .ok()?
        .scale,
    );
    // Some X11 accessibility providers already report scaled widget bounds.
    // Image points carry the capture's own mapping and can still be checked.
    if matches!(source, PointSource::Element) && scale != 1.0 {
        return None;
    }
    let physical = point.to_physical(scale);
    let x = i16::try_from(physical.x).ok()?;
    let y = i16::try_from(physical.y).ok()?;
    let (connection, screen) = x11rb::connect(None).ok()?;
    let root = connection.setup().roots.get(screen)?.root;
    let atom = |name| {
        connection
            .intern_atom(true, name)
            .ok()?
            .reply()
            .ok()
            .map(|reply| reply.atom)
            .filter(|atom| *atom != 0)
    };
    let wm_pid = atom(b"_NET_WM_PID")?;
    let wm_name = atom(b"_NET_WM_NAME");
    let frame_extents = atom(b"_NET_FRAME_EXTENTS");
    let property = |window, atom: Atom| {
        connection
            .get_property(false, window, atom, AtomEnum::ANY, 0, 512)
            .ok()?
            .reply()
            .ok()
            .filter(|property| property.type_ != 0)
    };
    let active = atom(b"_NET_ACTIVE_WINDOW").and_then(|atom| {
        property(root, atom)?
            .value32()?
            .next()
            .filter(|window| *window != 0)
    });

    // TranslateCoordinates returns the mapped child receiving the point.
    // Follow reparenting frames to the client window without moving the mouse.
    let mut parent = root;
    for _ in 0..16 {
        let hit = connection
            .translate_coordinates(root, parent, x, y)
            .ok()?
            .reply()
            .ok()?
            .child;
        if hit == 0 {
            return Some(false);
        }
        if property(hit, wm_pid).and_then(|reply| reply.value32()?.next()) == Some(pid) {
            let geometry = connection.get_geometry(hit).ok()?.reply().ok()?;
            let origin = connection
                .translate_coordinates(hit, root, 0, 0)
                .ok()?
                .reply()
                .ok()?;
            let title = wm_name
                .and_then(|name| property(hit, name))
                .or_else(|| property(hit, AtomEnum::WM_NAME.into()));
            let extents = frame_extents
                .and_then(|atom| {
                    let reply = property(hit, atom)?;
                    let mut values = reply.value32()?;
                    Some((
                        values.next()?,
                        values.next()?,
                        values.next()?,
                        values.next()?,
                    ))
                })
                .unwrap_or_default();
            let (left, right, top, bottom) = extents;
            let native_bounds = xa11y::Rect {
                x: i32::from(origin.dst_x).checked_sub(i32::try_from(left).ok()?)?,
                y: i32::from(origin.dst_y).checked_sub(i32::try_from(top).ok()?)?,
                width: u32::from(geometry.width)
                    .checked_add(left)?
                    .checked_add(right)?,
                height: u32::from(geometry.height)
                    .checked_add(top)?
                    .checked_add(bottom)?,
            }
            .to_logical(scale);
            if native_bounds == bounds
                && title.is_some_and(|title| title.value == name)
                && active.is_none_or(|active| active == hit)
            {
                return Some(true);
            }
        }
        parent = hit;
    }
    Some(false)
}
