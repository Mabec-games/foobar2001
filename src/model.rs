//! Tracks, playlists, tag reading and folder scanning.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use lofty::prelude::*;
use serde::{Deserialize, Serialize};

pub const AUDIO_EXTS: &[&str] = &[
    "mid", "midi", "spc", "rsn",
    "flac", "mp3", "mp2", "mp1", "m4a", "m4b", "mp4", "aac", "alac", "ogg", "oga", "wav", "wave",
    "aif", "aiff", "aifc", "caf", "mka", "webm",
    "mod", "xm", "s3m", "it", "mptm", "mtm", "669", "amf", "ams", "dbm", "dmf", "dsm",
    "far", "gdm", "med", "okt", "ptm", "stm", "ult", "umx",
];

pub fn is_audio(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Track {
    pub path: PathBuf,
    pub member: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub genre: String,
    pub date: String,
    pub track_no: u32,
    pub disc: u32,
    pub duration: f64,
    pub codec: String,
    pub bitrate: u32,
    pub sample_rate: u32,
    pub channels: u8,
    pub bits: u8,
    pub rg_track: Option<f32>,
    pub rg_album: Option<f32>,
    pub mtime: u64,
}

impl Track {
    pub fn title(&self) -> String {
        if self.title.is_empty() {
            self.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            self.title.clone()
        }
    }
    pub fn artist(&self) -> &str {
        if self.artist.is_empty() { "?" } else { &self.artist }
    }
    pub fn group_artist(&self) -> &str {
        if !self.album_artist.is_empty() {
            &self.album_artist
        } else if !self.artist.is_empty() {
            &self.artist
        } else {
            "(unknown artist)"
        }
    }
    pub fn album(&self) -> &str {
        if self.album.is_empty() { "(no album)" } else { &self.album }
    }
    pub fn year(&self) -> &str {
        self.date.get(..4).unwrap_or(&self.date)
    }
    /// foobar-ish "Artist - Album" column
    pub fn artist_album(&self) -> String {
        if self.album.is_empty() {
            self.artist().to_string()
        } else {
            format!("{} - {}", self.group_artist(), self.album)
        }
    }
    pub fn channels_str(&self) -> String {
        match self.channels {
            1 => "mono".into(),
            2 => "stereo".into(),
            6 => "5.1".into(),
            8 => "7.1".into(),
            0 => String::new(),
            n => format!("{n}ch"),
        }
    }
    pub fn matches(&self, needle_lower: &str) -> bool {
        needle_lower.is_empty()
            || [&self.title, &self.artist, &self.album, &self.album_artist, &self.genre]
                .iter()
                .any(|f| f.to_lowercase().contains(needle_lower))
            || self.path.to_string_lossy().to_lowercase().contains(needle_lower)
    }
}

fn parse_gain(s: &str) -> Option<f32> {
    s.trim().trim_end_matches("dB").trim_end_matches("db").trim().parse::<f32>().ok()
}

pub fn read_track(path: &Path) -> Track {
    let mut t = Track { path: path.to_path_buf(), ..Default::default() };
    t.mtime = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_uppercase();
    t.codec = ext.clone();
    let Ok(tf) = lofty::read_from_path(path) else { return t };
    let props = tf.properties();
    t.duration = props.duration().as_secs_f64();
    t.bitrate = props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0);
    t.sample_rate = props.sample_rate().unwrap_or(0);
    t.channels = props.channels().unwrap_or(0);
    t.bits = props.bit_depth().unwrap_or(0);
    t.codec = match tf.file_type() {
        lofty::file::FileType::Flac => "FLAC".into(),
        lofty::file::FileType::Mpeg => match ext.as_str() {
            "MP2" => "MP2".into(),
            "MP1" => "MP1".into(),
            _ => "MP3".into(),
        },
        lofty::file::FileType::Mp4 => {
            if t.bits > 0 { "ALAC".into() } else { "AAC".into() }
        }
        lofty::file::FileType::Aac => "AAC".into(),
        lofty::file::FileType::Vorbis => "Vorbis".into(),
        lofty::file::FileType::Opus => "Opus".into(),
        lofty::file::FileType::Wav => "PCM".into(),
        lofty::file::FileType::Aiff => "PCM".into(),
        _ => ext,
    };
    if let Some(tag) = tf.primary_tag().or_else(|| tf.first_tag()) {
        t.title = tag.title().map(|s| s.into_owned()).unwrap_or_default();
        t.artist = tag.artist().map(|s| s.into_owned()).unwrap_or_default();
        t.album = tag.album().map(|s| s.into_owned()).unwrap_or_default();
        t.genre = tag.genre().map(|s| s.into_owned()).unwrap_or_default();
        t.track_no = tag.track().unwrap_or(0);
        t.disc = tag.disk().unwrap_or(0);
        t.album_artist = tag.get_string(ItemKey::AlbumArtist).unwrap_or_default().to_string();
        t.date = tag
            .get_string(ItemKey::RecordingDate)
            .or_else(|| tag.get_string(ItemKey::Year))
            .or_else(|| tag.get_string(ItemKey::ReleaseDate))
            .or_else(|| tag.get_string(ItemKey::OriginalReleaseDate))
            .unwrap_or_default()
            .to_string();
        t.rg_track = tag.get_string(ItemKey::ReplayGainTrackGain).and_then(parse_gain);
        t.rg_album = tag.get_string(ItemKey::ReplayGainAlbumGain).and_then(parse_gain);
    }
    t
}

/// Expand files and folders into a sorted list of audio files.
pub fn collect_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            for e in walkdir::WalkDir::new(p).follow_links(true).into_iter().flatten() {
                if e.file_type().is_file() && is_audio(e.path()) {
                    out.push(e.path().to_path_buf());
                }
            }
        } else if p.is_file() && (is_audio(p) || is_playlist_file(p)) {
            if is_playlist_file(p) {
                out.extend(read_m3u(p));
            } else {
                out.push(p.clone());
            }
        }
    }
    // Natural-ish sort: folder, then file name.
    out.sort_by(|a, b| natord(&a.to_string_lossy(), &b.to_string_lossy()));
    out.dedup();
    out
}

/// Read tags for many files using all cores; `progress` is called with (done, total).
pub fn read_tracks(files: Vec<PathBuf>, progress: impl Fn(usize, usize) + Sync) -> Vec<Track> {
    let total = files.len();
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let chunk = total.div_ceil(threads).max(1);
    let mut results: Vec<Vec<Track>> = Vec::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|c| {
                let done = &done;
                let progress = &progress;
                s.spawn(move || {
                    c.iter()
                        .flat_map(|p| {
                            let t = read_track(p);
                            let d = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                            if d % 50 == 0 {
                                progress(d, total);
                            }
                            if t.codec == "RSN" {
                                if let Ok(entries) = crate::rsn::members(p) {
                                    return entries.into_iter().map(|name| Track {
                                        title: Path::new(&name).file_stem().unwrap_or_default().to_string_lossy().into(),
                                        member: Some(name), ..t.clone()
                                    }).collect();
                                }
                            }
                            vec![t]
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        for h in handles {
            results.push(h.join().unwrap_or_default());
        }
    });
    progress(total, total);
    results.into_iter().flatten().collect()
}

pub fn is_playlist_file(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "m3u" | "m3u8"))
}

pub fn read_m3u(p: &Path) -> Vec<PathBuf> {
    let base = p.parent().unwrap_or(Path::new("/"));
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let l = l.strip_prefix("file://").unwrap_or(l);
            let pb = PathBuf::from(l.replace('\\', "/"));
            if pb.is_absolute() { pb } else { base.join(pb) }
        })
        .filter(|p| p.is_file())
        .collect()
}

pub fn write_m3u(p: &Path, tracks: &[Track]) -> std::io::Result<()> {
    let mut s = String::from("#EXTM3U\n");
    for t in tracks {
        s.push_str(&format!(
            "#EXTINF:{},{} - {}\n{}\n",
            t.duration.round() as i64,
            t.artist(),
            t.title(),
            t.path.display()
        ));
    }
    std::fs::write(p, s)
}

/// Natural order comparison (so "2" < "10").
pub fn natord(a: &str, b: &str) -> std::cmp::Ordering {
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, _) => return std::cmp::Ordering::Less,
            (_, None) => return std::cmp::Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(c);
                    bi.next();
                }
                let o = na
                    .trim_start_matches('0')
                    .len()
                    .cmp(&nb.trim_start_matches('0').len())
                    .then_with(|| na.trim_start_matches('0').cmp(nb.trim_start_matches('0')));
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o != std::cmp::Ordering::Equal {
                    return o;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Playlist {
    pub id: u64,
    pub name: String,
    pub tracks: Vec<Track>,
    #[serde(skip)]
    pub sel: BTreeSet<usize>,
    #[serde(skip)]
    pub anchor: Option<usize>,
    #[serde(skip)]
    pub focus: Option<usize>,
}

impl Playlist {
    pub fn new(id: u64, name: impl Into<String>) -> Self {
        Playlist { id, name: name.into(), ..Default::default() }
    }
    pub fn total_duration(&self) -> f64 {
        self.tracks.iter().map(|t| t.duration).sum()
    }
}

pub fn fmt_time(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let s = secs as u64;
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

pub fn fmt_long_time(secs: f64) -> String {
    let s = secs as u64;
    let (d, h, m, s) = (s / 86400, (s / 3600) % 24, (s / 60) % 60, s % 60);
    if d > 0 {
        format!("{d}d {h}:{m:02}:{s:02}")
    } else {
        format!("{h}:{m:02}:{s:02}")
    }
}
