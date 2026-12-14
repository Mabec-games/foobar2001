//! Desktop integration: menu entry, desktop shortcut and icons.

use std::path::PathBuf;

pub const APP_ID: &str = "foobar2001";
pub const ICON_PNG: &[u8] = include_bytes!("../assets/foobar2001.png");

const MIME: &str = "audio/flac;audio/x-flac;audio/mpeg;audio/mp3;audio/mp4;audio/x-m4a;audio/aac;\
audio/ogg;audio/x-vorbis+ogg;audio/vorbis;audio/wav;audio/x-wav;audio/aiff;audio/x-aiff;\
audio/x-matroska;audio/webm;audio/x-mpegurl;";

/// The path the shortcut should launch: the AppImage itself when running from one.
fn exec_path() -> PathBuf {
    std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from(APP_ID))
}

fn icon_path(size: u32) -> PathBuf {
    data_home().join(format!("icons/hicolor/{size}x{size}/apps/{APP_ID}.png"))
}

fn desktop_entry() -> String {
    // Let launchers and Wayland taskbars bypass stale icon theme lookups.
    let icon = icon_path(512);
    let icon = icon.to_string_lossy().replace('\\', "\\\\");
    let exec = exec_path();
    let exec = exec.to_string_lossy();
    let quoted = if exec.contains(' ') { format!("\"{exec}\"") } else { exec.into_owned() };
    format!(
        "[Desktop Entry]\n\
Type=Application\n\
Name=foobar 2001\n\
GenericName=Music Player\n\
Comment=a Music Odyssey - an advanced audio player\n\
Exec={quoted} %F\n\
TryExec={quoted}\n\
Icon={icon}\n\
Terminal=false\n\
Categories=AudioVideo;Audio;Player;\n\
Keywords=music;audio;player;playlist;flac;\n\
MimeType={MIME}\n\
StartupWMClass={APP_ID}\n\
StartupNotify=true\n"
    )
}

fn data_home() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".local/share"))
}

fn icon_sizes() -> Vec<(u32, Vec<u8>)> {
    let Ok(img) = image::load_from_memory(ICON_PNG) else { return vec![] };
    [16u32, 32, 48, 64, 128, 256]
        .into_iter()
        .filter_map(|s| {
            let r = img.resize_exact(s, s, image::imageops::FilterType::Lanczos3);
            let mut buf = std::io::Cursor::new(Vec::new());
            r.write_to(&mut buf, image::ImageFormat::Png).ok()?;
            Some((s, buf.into_inner()))
        })
        .collect()
}

/// Install the menu entry + icons, and optionally a shortcut on the desktop.
pub fn install(on_desktop: bool) -> Result<String, String> {
    let data = data_home();
    let original = icon_path(512);
    std::fs::create_dir_all(original.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(original, ICON_PNG).map_err(|e| e.to_string())?;
    for (size, png) in icon_sizes() {
        let path = icon_path(size);
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(path, png).map_err(|e| e.to_string())?;
    }
    let apps = data.join("applications");
    std::fs::create_dir_all(&apps).map_err(|e| e.to_string())?;
    let entry = desktop_entry();
    let menu_file = apps.join(format!("{APP_ID}.desktop"));
    std::fs::write(&menu_file, &entry).map_err(|e| e.to_string())?;
    let _ = std::process::Command::new("update-desktop-database").arg(&apps).output();
    let _ = std::process::Command::new("gtk-update-icon-cache")
        .args(["-f", "-t"])
        .arg(data.join("icons/hicolor"))
        .output();
    let mut msg = format!("Added to the application menu ({})", menu_file.display());
    if on_desktop {
        let desk = desktop_folder().ok_or("no Desktop folder found")?;
        std::fs::create_dir_all(&desk).map_err(|e| e.to_string())?;
        let f = desk.join(format!("{APP_ID}.desktop"));
        std::fs::write(&f, &entry).map_err(|e| e.to_string())?;
        set_executable(&f);
        // GNOME/Nautilus & Nemo: mark launcher as trusted so it doesn't ask.
        let _ = std::process::Command::new("gio")
            .args(["set"])
            .arg(&f)
            .args(["metadata::trusted", "true"])
            .output();
        msg.push_str(&format!(" and the desktop ({})", f.display()));
    }
    Ok(msg)
}

pub fn uninstall() -> String {
    let data = data_home();
    let _ = std::fs::remove_file(data.join(format!("applications/{APP_ID}.desktop")));
    if let Some(d) = desktop_folder() {
        let _ = std::fs::remove_file(d.join(format!("{APP_ID}.desktop")));
    }
    for s in [16, 32, 48, 64, 128, 256, 512] {
        let _ = std::fs::remove_file(icon_path(s));
    }
    "Removed menu entry, desktop shortcut and icons".into()
}

pub fn is_installed() -> bool {
    data_home().join(format!("applications/{APP_ID}.desktop")).exists()
}

/// If installed but pointing to an old AppImage location, refresh it.
pub fn refresh_if_moved() {
    let f = data_home().join(format!("applications/{APP_ID}.desktop"));
    if let Ok(cur) = std::fs::read_to_string(&f) {
        if cur != desktop_entry() || std::fs::read(icon_path(512)).as_deref().ok() != Some(ICON_PNG) {
            let desk = desktop_folder()
                .map(|d| d.join(format!("{APP_ID}.desktop")))
                .is_some_and(|p| p.exists());
            let _ = install(desk);
        }
    }
}

/// The user's desktop folder: XDG user dirs, then `xdg-user-dir`, then ~/Desktop.
fn desktop_folder() -> Option<PathBuf> {
    if let Some(d) = dirs::desktop_dir() {
        return Some(d);
    }
    if let Ok(out) = std::process::Command::new("xdg-user-dir").arg("DESKTOP").output() {
        let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        if p.is_dir() && Some(p.as_path()) != dirs::home_dir().as_deref() {
            return Some(p);
        }
    }
    dirs::home_dir().map(|h| h.join("Desktop"))
}

fn set_executable(p: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(m) = std::fs::metadata(p) {
        let mut perm = m.permissions();
        perm.set_mode(perm.mode() | 0o755);
        let _ = std::fs::set_permissions(p, perm);
    }
}

pub fn open_folder(p: &std::path::Path) {
    let _ = std::process::Command::new("xdg-open").arg(p).spawn();
}
