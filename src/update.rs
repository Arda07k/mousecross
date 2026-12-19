//! Latest GitHub Release page. The app opens the browser; it does not
//! download or replace the installed exe (UAC + Defender stay on Setup).

pub const RELEASES_URL: &str = "https://github.com/Arda07k/mousecross/releases/latest";

pub fn open_page() {
    crate::tray::open_url(RELEASES_URL);
}
