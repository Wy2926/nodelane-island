//! Minimal X11 backend: one depth-32 override-redirect window pinned to the top of the
//! screen, an XShape input region so the transparent area never swallows pointer events,
//! and ZPixmap uploads for the dirty rectangle.

use x11rb::connection::Connection;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

/// Screen-space DIP coordinates of the window, plus the device pixel scale used to
/// convert `island-core` DIP geometry into pixels.
#[derive(Clone, Copy, Debug)]
pub struct Surface {
    pub width: u16,
    pub height: u16,
    pub scale: f32,
}

pub struct X11 {
    pub conn: RustConnection,
    pub win: Window,
    gc: Gcontext,
    pub surface: Surface,
}

impl X11 {
    pub fn connect() -> Result<Self, Box<dyn std::error::Error>> {
        let (conn, screen_num) = RustConnection::connect(None)?;
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        // Pixels are uploaded as premultiplied BGRA, which matches the byte layout of the
        // conventional 32-bit TrueColor visual (mask 0xFF0000 / 0xFF00 / 0xFF, alpha 0xFF000000).
        let visual = screen
            .allowed_depths
            .iter()
            .find(|d| d.depth == 32)
            .and_then(|d| {
                let visuals: Vec<_> = d
                    .visuals
                    .iter()
                    .filter(|v| v.class == VisualClass::TRUE_COLOR)
                    .collect();
                visuals
                    .iter()
                    .find(|v| (v.red_mask, v.green_mask, v.blue_mask) == (0xFF_0000, 0xFF_00, 0xFF))
                    .or_else(|| visuals.first())
                    .copied()
            })
            .ok_or("no 32-bit TrueColor visual; a compositing manager is required")?;

        let scale = device_scale(&conn, root);
        let dip_w = f32::from(screen.width_in_pixels) / scale;
        let dip_h = f32::from(screen.height_in_pixels) / scale;
        // A full-width strip is cheaper to keep in place than re-centering a capsule
        // that grows, and the input shape keeps the rest of it click-through.
        let strip_dip = 520f32.min(dip_h);
        let width = (dip_w * scale).round().clamp(1., f32::from(u16::MAX)) as u16;
        let height = (strip_dip * scale).round().clamp(1., f32::from(u16::MAX)) as u16;

        let cmap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, cmap, root, visual.visual_id)?;
        let win = conn.generate_id()?;
        let aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .colormap(cmap)
            .override_redirect(1)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION
                    | EventMask::LEAVE_WINDOW
                    | EventMask::STRUCTURE_NOTIFY,
            );
        conn.create_window(
            32,
            win,
            root,
            0,
            0,
            width,
            height,
            0,
            WindowClass::INPUT_OUTPUT,
            visual.visual_id,
            &aux,
        )?;

        let atoms = Atoms::new(&conn)?;
        set_atoms(
            &conn,
            win,
            atoms.wm_window_type,
            &[atoms.wm_window_type_notification],
        )?;
        set_atoms(
            &conn,
            win,
            atoms.net_wm_state,
            &[atoms.net_wm_state_above, atoms.net_wm_state_sticky],
        )?;
        conn.map_window(win)?;
        conn.flush()?;

        let gc = conn.generate_id()?;
        conn.create_gc(gc, win, &CreateGCAux::new().foreground(0).background(0))?;
        conn.flush()?;

        Ok(Self {
            conn,
            win,
            gc,
            surface: Surface {
                width,
                height,
                scale,
            },
        })
    }

    /// Replace the input region with `rects` in window-local device pixels. An empty list
    /// makes the whole window click-through.
    pub fn set_input(
        &self,
        rects: &[(i16, i16, u16, u16)],
    ) -> Result<(), x11rb::errors::ConnectionError> {
        let rects: Vec<Rectangle> = rects
            .iter()
            .map(|&(x, y, w, h)| Rectangle {
                x,
                y,
                width: w,
                height: h,
            })
            .collect();
        self.conn.shape_rectangles(
            shape::SO::SET,
            shape::SK::INPUT,
            ClipOrdering::UNSORTED,
            self.win,
            0,
            0,
            &rects,
        )?;
        self.conn.flush()
    }

    /// Upload `data` (premultiplied BGRA, `rows` lines of `width` pixels) to the window.
    pub fn put_bgra(
        &self,
        x: i16,
        y: i16,
        width: u16,
        height: u16,
        data: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        let stride = usize::from(width) * 4;
        let budget = (usize::from(self.conn.setup().maximum_request_length) * 4).saturating_sub(64);
        let rows = (budget / stride.max(1)).max(1).min(usize::from(height));
        let mut row = 0usize;
        while row < usize::from(height) {
            let chunk = rows.min(usize::from(height) - row);
            let slice = &data[row * stride..(row + chunk) * stride];
            self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.win,
                self.gc,
                width,
                chunk as u16,
                x,
                y + row as i16,
                0,
                32,
                slice,
            )?;
            row += chunk;
        }
        self.conn.flush()?;
        Ok(())
    }

    pub fn surface(&self) -> &Surface {
        &self.surface
    }

    /// Drain all queued X events without blocking.
    pub fn take_events(&self) -> Vec<x11rb::protocol::Event> {
        let mut events = Vec::new();
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            events.push(event);
        }
        events
    }

    /// Block until the X connection has something to read or `timeout` elapses.
    pub fn wait(&self, timeout: Option<std::time::Duration>) -> bool {
        use std::os::fd::AsRawFd;
        let fd = self.conn.stream().as_raw_fd();
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = match timeout {
            Some(d) => (d.as_millis().min(i32::MAX as u128)) as i32,
            None => -1,
        };
        // SAFETY: `pfd` is a single valid pollfd for the duration of the call.
        let ready = unsafe { libc::poll(&mut pfd, 1, ms) };
        ready > 0 && pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0
    }
}

fn device_scale(conn: &RustConnection, root: Window) -> f32 {
    if let Ok(raw) = std::env::var("ISLAND_SCALE")
        && let Ok(v) = raw.parse::<f32>()
        && (0.5..=4.).contains(&v)
    {
        return v;
    }
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            4096,
        )
        .ok()
        .and_then(|r| r.reply().ok());
    if let Some(reply) = reply {
        let text = String::from_utf8_lossy(&reply.value);
        if let Some(scale) = scale_from_xft(&text) {
            return scale;
        }
    }
    1.
}

/// Read `Xft.dpi` out of the root window's `RESOURCE_MANAGER` string. Returns the
/// device scale clamped to the 1x..4x range the shell supports.
fn scale_from_xft(text: &str) -> Option<f32> {
    let idx = text.find("Xft.dpi:")?;
    let rest = &text[idx + "Xft.dpi:".len()..];
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let dpi = digits.parse::<f32>().ok()?;
    if dpi < 48. {
        return None;
    }
    Some((dpi / 96.).clamp(1., 4.))
}

struct Atoms {
    wm_window_type: Atom,
    wm_window_type_notification: Atom,
    net_wm_state: Atom,
    net_wm_state_above: Atom,
    net_wm_state_sticky: Atom,
}

impl Atoms {
    fn new(conn: &RustConnection) -> Result<Self, x11rb::errors::ReplyOrIdError> {
        let intern = |name: &str| -> Result<Atom, x11rb::errors::ReplyOrIdError> {
            Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
        };
        Ok(Self {
            wm_window_type: intern("_NET_WM_WINDOW_TYPE")?,
            wm_window_type_notification: intern("_NET_WM_WINDOW_TYPE_NOTIFICATION")?,
            net_wm_state: intern("_NET_WM_STATE")?,
            net_wm_state_above: intern("_NET_WM_STATE_ABOVE")?,
            net_wm_state_sticky: intern("_NET_WM_STATE_STICKY")?,
        })
    }
}

fn set_atoms(
    conn: &RustConnection,
    win: Window,
    property: Atom,
    atoms: &[Atom],
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = atom_bytes(atoms);
    conn.change_property(
        PropMode::REPLACE,
        win,
        property,
        AtomEnum::ATOM,
        32,
        atoms.len() as u32,
        &bytes,
    )?
    .check()
    .map_err(Into::into)
}

fn atom_bytes(atoms: &[Atom]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(atoms.len() * 4);
    for atom in atoms {
        bytes.extend_from_slice(&atom.to_ne_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xft_dpi_maps_to_device_scale() {
        assert_eq!(scale_from_xft("Xft.dpi:\t144"), Some(1.5));
        assert_eq!(
            scale_from_xft("Xft.antialias: 1\nXft.dpi: 192\n"),
            Some(2.0)
        );
        assert_eq!(scale_from_xft("Xft.dpi: 96"), Some(1.0));
    }

    #[test]
    fn xft_scale_is_clamped_to_supported_range() {
        // Below 96 DPI never shrinks the shell below 1x; very high DPI caps at 4x.
        assert_eq!(scale_from_xft("Xft.dpi: 48"), Some(1.0));
        assert_eq!(scale_from_xft("Xft.dpi: 384"), Some(4.0));
        assert_eq!(scale_from_xft("Xft.dpi: 10000"), Some(4.0));
    }

    #[test]
    fn missing_or_invalid_xft_dpi_is_rejected() {
        assert_eq!(scale_from_xft("Xft.antialias: 1\n"), None);
        assert_eq!(scale_from_xft("Xft.dpi: 40"), None);
        assert_eq!(scale_from_xft("Xft.dpi: abc"), None);
        assert_eq!(scale_from_xft("Xft.dpi:"), None);
    }

    #[test]
    fn atoms_are_encoded_as_native_endian_u32() {
        assert!(atom_bytes(&[]).is_empty());
        let bytes = atom_bytes(&[0x0102_0304, 0xAABB_CCDD]);
        assert_eq!(bytes.len(), 8);
        let mut expected = Vec::new();
        expected.extend_from_slice(&0x0102_0304u32.to_ne_bytes());
        expected.extend_from_slice(&0xAABB_CCDDu32.to_ne_bytes());
        assert_eq!(bytes, expected);
    }
}
