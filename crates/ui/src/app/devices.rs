//! Phones and cameras (MTP, `rc_core::mtp`): the device list `mtp:` (button
//! after the Network globe, `Devices` command, typed in the path bar) and
//! the phone picture used for it and for the devices in it.

use super::*;
use iced::widget::image;

#[derive(Debug, Clone)]
pub enum DevMsg {
    /// The button of `side` was clicked.
    Open(usize),
    /// The button of `side` was middle-clicked: the list in a new tab.
    OpenTab(usize),
}

impl App {
    /// The `Devices` command or button: the device list in `side` (listed
    /// again if it is shown already).
    pub(super) fn open_devices(&mut self, side: usize) -> Task<Message> {
        self.leave_edits();
        self.focus_panel(side);
        self.start_nav(side, Nav::to(mtp::list_path()))
    }

    pub(super) fn devices_update(&mut self, msg: DevMsg) -> Task<Message> {
        match msg {
            DevMsg::Open(side) => self.open_devices(side),
            DevMsg::OpenTab(side) => {
                self.leave_edits();
                self.open_tab(side, mtp::list_path(), false)
            }
        }
    }

    /// `side` arrived at a folder: on an empty device list, says how to get
    /// a device there.
    pub(super) fn devices_arrived(&mut self, side: usize) {
        let panel = self.panel(side);
        if mtp::is_list(&panel.path) && panel.results().is_none() && panel.entries.iter().all(Entry::is_parent) {
            self.info(mtp::NO_DEVICES);
        }
    }
}

/// The Devices button's picture and the icon of devices: a phone (rounded
/// outline, a screen line, a button dot), drawn once at 32 px with smooth
/// edges.
pub(super) fn phone_icon() -> image::Handle {
    static ICON: std::sync::OnceLock<image::Handle> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        const N: usize = 32;
        let rgb = [0x4f, 0xa3, 0x6b];
        // Half sizes and corner radius of the body, centred.
        let (c, hw, hh, r) = (15.5f32, 8.0f32, 13.5f32, 3.0f32);
        let mut px = vec![0u8; N * N * 4];
        for y in 0..N {
            for x in 0..N {
                let (dx, dy) = ((x as f32 - c).abs(), (y as f32 - c).abs());
                // Signed distance to the rounded rectangle's edge.
                let (qx, qy) = (dx - (hw - r), dy - (hh - r));
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                let edge = outside + qx.max(qy).min(0.0) - r;
                let mut dist = edge.abs();
                let (fx, fy) = (x as f32 - c, y as f32 - c);
                if edge < 0.0 {
                    // The screen's bottom edge and the button.
                    if fx.abs() <= hw - 3.0 {
                        dist = dist.min((fy - (hh - 6.0)).abs());
                    }
                    let button = (fx * fx + (fy - (hh - 3.0)).powi(2)).sqrt();
                    dist = dist.min((button - 0.8).max(0.0));
                }
                let alpha = (1.6 - dist).clamp(0.0, 1.0);
                let i = (y * N + x) * 4;
                px[i..i + 3].copy_from_slice(&rgb);
                px[i + 3] = (alpha * 255.0) as u8;
            }
        }
        image::Handle::from_rgba(N as u32, N as u32, px)
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_is_drawn() {
        let _ = phone_icon();
    }
}
