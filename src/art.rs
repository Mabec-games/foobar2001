//! Album art: embedded pictures first, then common image files next to the track.

use std::path::{Path, PathBuf};

use lofty::prelude::*;

const NAMES: &[&str] = &["cover", "folder", "front", "album", "albumart", "albumartsmall"];
const EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp", "gif"];

/// The cache key: tracks from one folder with one album share artwork.
pub fn art_key(path: &Path, album: &str) -> String {
    format!("{}|{}", path.parent().map(|p| p.display().to_string()).unwrap_or_default(), album)
}

pub fn embedded(path: &Path) -> Option<Vec<u8>> {
    let tf = lofty::read_from_path(path).ok()?;
    let mut best: Option<Vec<u8>> = None;
    for tag in tf.tags() {
        for pic in tag.pictures() {
            if pic.pic_type() == lofty::picture::PictureType::CoverFront {
                return Some(pic.data().to_vec());
            }
            if best.is_none() {
                best = Some(pic.data().to_vec());
            }
        }
    }
    best
}

pub fn folder_image(path: &Path) -> Option<PathBuf> {
    let dir = path.parent()?;
    let mut images: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| EXTS.contains(&e.to_ascii_lowercase().as_str()))
        })
        .collect();
    images.sort();
    let stem = |p: &PathBuf| {
        p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
    };
    for n in NAMES {
        if let Some(p) = images.iter().find(|p| stem(p) == *n || stem(p).starts_with(n)) {
            return Some(p.clone());
        }
    }
    images.into_iter().next()
}

/// Decode and downscale to at most `max` px on the long side.
pub fn load(path: &Path, max: u32) -> Option<egui::ColorImage> {
    let bytes = embedded(path).or_else(|| std::fs::read(folder_image(path)?).ok())?;
    let img = image::load_from_memory(&bytes).ok()?;
    let img = if img.width() > max || img.height() > max {
        img.resize(max, max, image::imageops::FilterType::Lanczos3)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}
