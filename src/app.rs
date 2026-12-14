//! The foobar-style user interface.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Key, Layout, Modifiers, Pos2, Rect, RichText,
    Sense, Stroke, TextureHandle, Vec2, pos2, vec2,
};
use egui_extras::{Column, TableBuilder};
use image::AnimationDecoder;
use serde::{Deserialize, Serialize};

use crate::art;
use crate::audio::{PlayItem, Player};
use crate::vis::{Spectrum, VisMode, Visualizer};
use crate::wayland_dnd::DndEvent;
use crate::desktop;
use crate::model::{self, Playlist, Track, fmt_long_time, fmt_time};
use crate::mpris::{self, Mpris};

pub const APP_TITLE: &str = "foobar 2001";
pub const APP_SUBTITLE: &str = "a Music Odyssey";
const LIB_PLAYLIST: &str = "Library Selection";
pub const ACCENT: Color32 = Color32::from_rgb(0xE0, 0x7B, 0x26);

// ---------------------------------------------------------------------------------------------
// Settings & persistence

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Order {
    #[default]
    Default,
    RepeatPlaylist,
    RepeatTrack,
    Random,
    ShuffleTracks,
}

impl Order {
    const ALL: [Order; 5] =
        [Order::Default, Order::RepeatPlaylist, Order::RepeatTrack, Order::Random, Order::ShuffleTracks];
    fn label(self) -> &'static str {
        match self {
            Order::Default => "Default",
            Order::RepeatPlaylist => "Repeat (playlist)",
            Order::RepeatTrack => "Repeat (track)",
            Order::Random => "Random",
            Order::ShuffleTracks => "Shuffle (tracks)",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RgMode {
    Off,
    #[default]
    Track,
    Album,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub radio_favorites: Vec<crate::radio::Station>,
    pub volume_db: f32,
    pub order: Order,
    pub theme: ThemeChoice,
    pub show_left: bool,
    pub show_art: bool,
    pub show_spectrum: bool,
    pub library_folders: Vec<PathBuf>,
    pub active_playlist: usize,
    pub replaygain: RgMode,
    pub preamp_db: f32,
    pub cursor_follows_playback: bool,
    pub col_codec: bool,
    pub col_bitrate: bool,
    pub col_year: bool,
    pub col_genre: bool,
    pub asked_shortcut: bool,
    pub ui_scale: f32,
    pub show_vis: bool,
    pub vis_mode: VisMode,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            radio_favorites: Vec::new(),
            volume_db: 0.0,
            order: Order::Default,
            theme: ThemeChoice::System,
            show_left: true,
            show_art: true,
            show_spectrum: true,
            library_folders: dirs::audio_dir().into_iter().collect(),
            active_playlist: 0,
            replaygain: RgMode::Track,
            preamp_db: 0.0,
            cursor_follows_playback: true,
            col_codec: false,
            col_bitrate: false,
            col_year: false,
            col_genre: false,
            asked_shortcut: false,
            ui_scale: 1.0,
            show_vis: false,
            vis_mode: VisMode::Spectrum,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct PlaylistStore {
    next_id: u64,
    playlists: Vec<Playlist>,
}

fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join(desktop::APP_ID)
}
fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join(desktop::APP_ID)
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(p: PathBuf) -> T {
    std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_json<T: Serialize>(p: PathBuf, v: &T) {
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(b) = serde_json::to_vec(v) {
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(tmp, p);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Background jobs

enum AddTarget {
    Playlist(u64),
    NewPlaylist(String),
}

enum Job {
    Tracks { target: AddTarget, tracks: Vec<Track>, play: bool },
    Library(Vec<Track>),
    Progress(String),
    Art(String, Option<egui::ColorImage>),
    Picked(Picked),
}

enum Picked {
    Files(AddTarget, Vec<PathBuf>),
    LibraryFolder(PathBuf),
    SavePlaylist(u64, PathBuf),
}

// ---------------------------------------------------------------------------------------------
// Album list

struct AlbumNode {
    name: String,
    year: String,
    tracks: Vec<usize>,
}
struct ArtistNode {
    name: String,
    albums: Vec<AlbumNode>,
}

fn build_tree(lib: &[Track], filter: &str) -> Vec<ArtistNode> {
    let f = filter.to_lowercase();
    let mut map: BTreeMap<String, (String, BTreeMap<String, AlbumNode>)> = BTreeMap::new();
    for (i, t) in lib.iter().enumerate() {
        if !t.matches(&f) {
            continue;
        }
        let artist = t.group_artist().to_string();
        let e = map
            .entry(artist.to_lowercase())
            .or_insert_with(|| (artist.clone(), BTreeMap::new()));
        let akey = format!("{} {}", t.year(), t.album().to_lowercase());
        e.1.entry(akey)
            .or_insert_with(|| AlbumNode {
                name: t.album().to_string(),
                year: t.year().to_string(),
                tracks: vec![],
            })
            .tracks
            .push(i);
    }
    let mut out: Vec<ArtistNode> = map
        .into_values()
        .map(|(name, albums)| ArtistNode { name, albums: albums.into_values().collect() })
        .collect();
    out.sort_by(|a, b| model::natord(&a.name, &b.name));
    out
}

fn sort_for_album(lib: &[Track], idx: &mut [usize]) {
    idx.sort_by(|&a, &b| {
        let (a, b) = (&lib[a], &lib[b]);
        model::natord(a.group_artist(), b.group_artist())
            .then_with(|| a.year().cmp(b.year()))
            .then_with(|| model::natord(&a.album, &b.album))
            .then_with(|| a.disc.cmp(&b.disc))
            .then_with(|| a.track_no.cmp(&b.track_no))
            .then_with(|| model::natord(&a.path.to_string_lossy(), &b.path.to_string_lossy()))
    });
}

// ---------------------------------------------------------------------------------------------
// Transport icons (vector-drawn so they're crisp at every scale)

#[derive(Clone, Copy)]
enum Icon {
    Stop,
    Play,
    Pause,
    Prev,
    Next,
    Random,
}

fn icon_button(ui: &mut egui::Ui, icon: Icon, active: bool, tip: &str) -> egui::Response {
    let size = vec2(30.0, 28.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let vis = ui.visuals();
    let bg = if resp.is_pointer_button_down_on() {
        Some(vis.widgets.active.bg_fill)
    } else if resp.hovered() {
        Some(vis.widgets.hovered.weak_bg_fill)
    } else {
        None
    };
    let p = ui.painter();
    if let Some(bg) = bg {
        p.rect_filled(rect, CornerRadius::same(6), bg);
    }
    let col = if active { ACCENT } else { vis.strong_text_color() };
    let c = rect.center();
    let s = 6.0;
    let tri = |p: &egui::Painter, pts: Vec<Pos2>| {
        p.add(egui::Shape::convex_polygon(pts, col, Stroke::NONE));
    };
    let bar = |p: &egui::Painter, x: f32, w: f32| {
        p.rect_filled(
            Rect::from_min_max(pos2(x, c.y - s), pos2(x + w, c.y + s)),
            CornerRadius::same(1),
            col,
        );
    };
    match icon {
        Icon::Stop => {
            p.rect_filled(Rect::from_center_size(c, vec2(2.0 * s - 1.0, 2.0 * s - 1.0)), CornerRadius::same(2), col);
        }
        Icon::Play => tri(p, vec![pos2(c.x - s + 1.0, c.y - s), pos2(c.x + s + 1.0, c.y), pos2(c.x - s + 1.0, c.y + s)]),
        Icon::Pause => {
            bar(p, c.x - s + 1.0, 4.0);
            bar(p, c.x + s - 5.0, 4.0);
        }
        Icon::Prev => {
            bar(p, c.x - s, 2.5);
            tri(p, vec![pos2(c.x + s, c.y - s), pos2(c.x + s, c.y + s), pos2(c.x - s + 2.0, c.y)]);
        }
        Icon::Next => {
            tri(p, vec![pos2(c.x - s, c.y - s), pos2(c.x + s - 2.0, c.y), pos2(c.x - s, c.y + s)]);
            bar(p, c.x + s - 2.5, 2.5);
        }
        Icon::Random => {
            let st = Stroke::new(1.8, col);
            let (l, r, t, b) = (c.x - s, c.x + s - 2.0, c.y - s * 0.6, c.y + s * 0.6);
            let curve = |a: Pos2, d: Pos2| {
                egui::epaint::CubicBezierShape::from_points_stroke(
                    [a, pos2((a.x + d.x) / 2.0, a.y), pos2((a.x + d.x) / 2.0, d.y), d],
                    false,
                    Color32::TRANSPARENT,
                    st,
                )
            };
            p.add(curve(pos2(l, b), pos2(r, t)));
            p.add(curve(pos2(l, t), pos2(r, b)));
            for y in [t, b] {
                tri(p, vec![pos2(r, y - 3.5), pos2(r + 4.0, y), pos2(r, y + 3.5)]);
            }
        }
    }
    resp.on_hover_text(tip)
}

// ---------------------------------------------------------------------------------------------

struct Playing {
    play_id: u64,
    pl_id: u64,
    index: usize,
    track: Track,
}

pub struct App {
    identify_metadata: Option<Receiver<Option<String>>>,
    identify_result: String,
    identify_rx: Option<Receiver<Result<String, String>>>,
    identify_recording: Option<Instant>,
    radio_lookup: Option<Receiver<crate::radio::Station>>,
    radio_browser: crate::radio::Browser,
    show_radio: bool,
    radio_connection: Option<std::sync::Arc<crate::radio::Connection>>,
    radio_status: String,
    radio_url: Option<String>,
    ctx: egui::Context,
    player: Player,
    s: Settings,
    playlists: Vec<Playlist>,
    next_pl_id: u64,
    active: usize,
    library: Vec<Track>,
    tree: Vec<ArtistNode>,
    tree_dirty: bool,
    lib_filter: String,
    lib_sel: Option<(usize, Option<usize>)>,
    playing: Option<Playing>,
    play_map: HashMap<u64, (u64, usize, Track)>,
    next_play_id: u64,
    next_for: Option<u64>,
    pending_start: Option<Instant>,
    history: Vec<(u64, usize)>,
    rng: u64,
    pos: f64,
    seek_drag: Option<f64>,
    job_tx: Sender<Job>,
    job_rx: Receiver<Job>,
    busy: Option<String>,
    art: HashMap<String, Option<TextureHandle>>,
    art_pending: HashSet<String>,
    status: Option<(String, Instant)>,
    renaming: Option<(usize, String)>,
    props: Option<Track>,
    show_prefs: bool,
    show_about: bool,
    stop_after_current: bool,
    spectrum: Spectrum,
    scroll_to: Option<usize>,
    dirty: bool,
    last_save: Instant,
    title: String,
    pl_filter: String,
    icon_tex: Option<TextureHandle>,
    about_logo_clicks: u8,
    about_dancer_frames: Vec<TextureHandle>,
    dance_frame: Option<usize>,
    vis: Visualizer,
    vis_full: bool,
    last_pointer_move: Instant,
    dnd_rx: Option<Receiver<DndEvent>>,
    dnd_hover: bool,
    mpris: Option<Mpris>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Vec<PathBuf>, start_vis: bool) -> Self {
        let ctx = cc.egui_ctx.clone();
        let s: Settings = load_json(config_dir().join("settings.json"));
        let mut store: PlaylistStore = load_json(data_dir().join("playlists.json"));
        if store.playlists.is_empty() {
            store.next_id = store.next_id.max(1);
            store.playlists.push(Playlist::new(store.next_id, "Default"));
            store.next_id += 1;
        }
        let library: Vec<Track> = load_json(data_dir().join("library.json"));
        let (job_tx, job_rx) = unbounded();
        let player = Player::new();
        player.set_volume(db_to_gain(s.volume_db));
        let active = s.active_playlist.min(store.playlists.len() - 1);
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E3779B97F4A7C15)
            | 1;
        let icon_tex = image::load_from_memory(desktop::ICON_PNG).ok().map(|img| {
            let img = img.resize(256, 256, image::imageops::FilterType::Lanczos3).to_rgba8();
            ctx.load_texture(
                "app-icon",
                egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw()),
                egui::TextureOptions::LINEAR,
            )
        });
        let about_dancer_frames = image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(include_bytes!("../assets/about_dancer.webp")))
            .ok()
            .map(|decoder| decoder.into_frames().collect_frames().unwrap_or_default())
            .unwrap_or_default()
            .into_iter()
            .enumerate()
            .map(|(i, frame)| {
                let buf = frame.into_buffer();
                let size = [buf.width() as usize, buf.height() as usize];
                let texture = ctx.load_texture(format!("about-dancer-{i}"), egui::ColorImage::from_rgba_unmultiplied(size, buf.as_raw()), egui::TextureOptions::NEAREST);
                texture
            })
            .collect();
        let mut app = App {
            ctx,
            player,
            s,
            next_pl_id: store.next_id.max(1),
            playlists: store.playlists,
            active,
            library,
            tree: vec![],
            tree_dirty: true,
            lib_filter: String::new(),
            lib_sel: None,
            playing: None,
            play_map: HashMap::new(),
            next_play_id: 1,
            next_for: None,
            pending_start: None,
            history: vec![],
            rng: seed,
            pos: 0.0,
            seek_drag: None,
            job_tx,
            job_rx,
            busy: None,
            art: HashMap::new(),
            art_pending: HashSet::new(),
            status: None,
            renaming: None,
            props: None,
            show_prefs: false,
            identify_metadata: None, identify_result: String::new(), identify_rx: None, identify_recording: None,
            radio_lookup: None, radio_browser: Default::default(), show_radio: false, radio_connection: None, radio_status: String::new(), radio_url: None,
            show_about: false,
            stop_after_current: false,
            spectrum: Spectrum::new(40),
            scroll_to: None,
            dirty: false,
            last_save: Instant::now(),
            title: String::new(),
            pl_filter: String::new(),
            icon_tex,
            about_logo_clicks: 0,
            about_dancer_frames,
            dance_frame: None,
            vis: Visualizer::new(),
            vis_full: start_vis,
            last_pointer_move: Instant::now(),
            dnd_rx: None,
            dnd_hover: false,
            mpris: None,
        };
        app.dnd_rx = start_wayland_dnd(cc);
        app.mpris = Mpris::start(&app.ctx, db_to_mpris_volume(app.s.volume_db), app.s.order);
        app.apply_theme();
        if !open.is_empty() {
            let id = app.playlists[app.active].id;
            app.add_paths(AddTarget::Playlist(id), open, true);
        }
        if app.library.is_empty() && !app.s.library_folders.is_empty() {
            app.rescan_library();
        }
        desktop::refresh_if_moved();
        app
    }

    // ----- helpers ---------------------------------------------------------------------------

    fn rand(&mut self) -> u64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        self.rng
    }

    fn notify(&mut self, msg: impl Into<String>) {
        self.status = Some((msg.into(), Instant::now()));
    }

    fn pl_index(&self, id: u64) -> Option<usize> {
        self.playlists.iter().position(|p| p.id == id)
    }

    fn apply_theme(&self) {
        self.ctx.set_theme(match self.s.theme {
            ThemeChoice::System => egui::ThemePreference::System,
            ThemeChoice::Light => egui::ThemePreference::Light,
            ThemeChoice::Dark => egui::ThemePreference::Dark,
        });
        self.ctx.set_zoom_factor(self.s.ui_scale.clamp(0.5, 3.0));
    }

    fn save(&mut self) {
        self.s.active_playlist = self.active;
        save_json(config_dir().join("settings.json"), &self.s);
        let store = PlaylistStore { next_id: self.next_pl_id, playlists: self.playlists.clone() };
        save_json(data_dir().join("playlists.json"), &store);
        self.dirty = false;
        self.last_save = Instant::now();
    }

    fn new_playlist(&mut self, name: impl Into<String>) -> usize {
        let id = self.next_pl_id;
        self.next_pl_id += 1;
        self.playlists.push(Playlist::new(id, name));
        self.dirty = true;
        self.playlists.len() - 1
    }

    fn unique_name(&self, base: &str) -> String {
        if !self.playlists.iter().any(|p| p.name == base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base} ({n})")).find(|n| !self.playlists.iter().any(|p| &p.name == n)).unwrap()
    }

    // ----- adding files ----------------------------------------------------------------------

    fn add_paths(&mut self, target: AddTarget, paths: Vec<PathBuf>, play: bool) {
        let tx = self.job_tx.clone();
        let ctx = self.ctx.clone();
        self.busy = Some("Reading files…".into());
        std::thread::spawn(move || {
            let files = model::collect_files(&paths);
            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let tracks = model::read_tracks(files, move |d, t| {
                let _ = tx2.send(Job::Progress(format!("Reading tags {d}/{t}")));
                ctx2.request_repaint();
            });
            let _ = tx.send(Job::Tracks { target, tracks, play });
            ctx.request_repaint();
        });
    }

    fn rescan_library(&mut self) {
        let folders = self.s.library_folders.clone();
        let old: HashMap<PathBuf, Track> =
            self.library.iter().map(|t| (t.path.clone(), t.clone())).collect();
        let tx = self.job_tx.clone();
        let ctx = self.ctx.clone();
        self.busy = Some("Scanning library…".into());
        std::thread::spawn(move || {
            let files = model::collect_files(&folders);
            let mut keep = Vec::new();
            let mut todo = Vec::new();
            for f in files {
                let mtime = std::fs::metadata(&f)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                match old.get(&f) {
                    Some(t) if t.mtime == mtime && t.codec != "RSN" => keep.push(t.clone()),
                    _ => todo.push(f),
                }
            }
            let tx2 = tx.clone();
            let ctx2 = ctx.clone();
            let mut fresh = model::read_tracks(todo, move |d, t| {
                let _ = tx2.send(Job::Progress(format!("Library: reading {d}/{t}")));
                ctx2.request_repaint();
            });
            keep.append(&mut fresh);
            let _ = tx.send(Job::Library(keep));
            ctx.request_repaint();
        });
    }

    fn pick(&self, what: &'static str) {
        let tx = self.job_tx.clone();
        let ctx = self.ctx.clone();
        let active_id = self.playlists[self.active].id;
        let active_name = self.playlists[self.active].name.clone();
        std::thread::spawn(move || {
            let audio: Vec<&str> = model::AUDIO_EXTS.iter().copied().chain(["m3u", "m3u8"]).collect();
            let res = match what {
                "files" => rfd::FileDialog::new()
                    .set_title("Add files")
                    .add_filter("Audio files", &audio)
                    .add_filter("All files", &["*"])
                    .pick_files()
                    .map(|f| Picked::Files(AddTarget::Playlist(active_id), f)),
                "folder" => rfd::FileDialog::new()
                    .set_title("Add folder")
                    .pick_folders()
                    .map(|f| Picked::Files(AddTarget::Playlist(active_id), f)),
                "open" => rfd::FileDialog::new()
                    .set_title("Load playlist")
                    .add_filter("Playlists", &["m3u", "m3u8"])
                    .pick_file()
                    .map(|f| {
                        let name = f.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                        Picked::Files(AddTarget::NewPlaylist(name), vec![f])
                    }),
                "save" => rfd::FileDialog::new()
                    .set_title("Save playlist")
                    .add_filter("M3U8 playlist", &["m3u8"])
                    .set_file_name(format!("{active_name}.m3u8"))
                    .save_file()
                    .map(|f| Picked::SavePlaylist(active_id, f)),
                "libfolder" => rfd::FileDialog::new()
                    .set_title("Add music folder")
                    .pick_folder()
                    .map(Picked::LibraryFolder),
                _ => None,
            };
            if let Some(r) = res {
                let _ = tx.send(Job::Picked(r));
                ctx.request_repaint();
            }
        });
    }

    fn poll_jobs(&mut self) {
        while let Ok(job) = self.job_rx.try_recv() {
            match job {
                Job::Progress(s) => self.busy = Some(s),
                Job::Tracks { target, tracks, play } => {
                    self.busy = None;
                    let pi = match target {
                        AddTarget::Playlist(id) => self.pl_index(id),
                        AddTarget::NewPlaylist(name) => {
                            let name = self.unique_name(&name);
                            Some(self.new_playlist(name))
                        }
                    };
                    let Some(pi) = pi else { continue };
                    let n = tracks.len();
                    let start = self.playlists[pi].tracks.len();
                    self.playlists[pi].tracks.extend(tracks);
                    self.dirty = true;
                    self.next_for = None;
                    self.notify(format!("Added {n} item{}", if n == 1 { "" } else { "s" }));
                    if play && n > 0 {
                        self.active = pi;
                        self.play_at(pi, start);
                    }
                }
                Job::Library(lib) => {
                    self.busy = None;
                    let n = lib.len();
                    self.library = lib;
                    self.tree_dirty = true;
                    save_json(data_dir().join("library.json"), &self.library);
                    self.notify(format!("Library updated: {n} tracks"));
                }
                Job::Art(key, img) => {
                    self.art_pending.remove(&key);
                    let tex = img.map(|i| self.ctx.load_texture(&key, i, egui::TextureOptions::LINEAR));
                    if self.art.len() > 64 {
                        self.art.clear();
                    }
                    self.art.insert(key, tex);
                }
                Job::Picked(p) => match p {
                    Picked::Files(t, f) => self.add_paths(t, f, false),
                    Picked::LibraryFolder(f) => {
                        if !self.s.library_folders.contains(&f) {
                            self.s.library_folders.push(f);
                            self.dirty = true;
                            self.rescan_library();
                        }
                    }
                    Picked::SavePlaylist(id, f) => {
                        if let Some(pi) = self.pl_index(id) {
                            let f = if f.extension().is_none() { f.with_extension("m3u8") } else { f };
                            match model::write_m3u(&f, &self.playlists[pi].tracks) {
                                Ok(()) => self.notify(format!("Saved {}", f.display())),
                                Err(e) => self.notify(format!("Save failed: {e}")),
                            }
                        }
                    }
                },
            }
        }
    }

    // ----- playback --------------------------------------------------------------------------

    fn gain_for(&self, t: &Track) -> f32 {
        let db = match self.s.replaygain {
            RgMode::Off => None,
            RgMode::Track => t.rg_track.or(t.rg_album),
            RgMode::Album => t.rg_album.or(t.rg_track),
        };
        match db {
            Some(db) => db_to_gain(db + self.s.preamp_db),
            None => 1.0,
        }
    }

    fn alloc_play(&mut self, pl_id: u64, index: usize, track: Track) -> PlayItem {
        let id = self.next_play_id;
        self.next_play_id += 1;
        let item = PlayItem { id, radio: None, member: track.member.clone(), path: track.path.clone(), gain: self.gain_for(&track) };
        self.play_map.insert(id, (pl_id, index, track));
        if self.play_map.len() > 64 {
            self.play_map.retain(|k, _| *k + 32 > id);
        }
        item
    }

    fn play_at(&mut self, pi: usize, idx: usize) {
        let Some(t) = self.playlists.get(pi).and_then(|p| p.tracks.get(idx)).cloned() else { return };
        let pl_id = self.playlists[pi].id;
        let item = self.alloc_play(pl_id, idx, t.clone());
        let play_id = item.id;
        self.player.cancel_capture();
        self.identify_recording = None;
        self.identify_metadata = None;
        self.cancel_radio();
        self.player.play(item);
        self.playing = Some(Playing { play_id, pl_id, index: idx, track: t });
        self.history.push((pl_id, idx));
        self.pending_start = Some(Instant::now());
        self.next_for = None;
        self.pos = 0.0;
        if self.s.cursor_follows_playback && pi == self.active {
            let pl = &mut self.playlists[pi];
            pl.sel.clear();
            pl.sel.insert(idx);
            pl.focus = Some(idx);
            pl.anchor = Some(idx);
            self.scroll_to = Some(idx);
        }
    }

    fn compute_next(&mut self, pl_id: u64, idx: usize) -> Option<usize> {
        let n = self.playlists.iter().find(|p| p.id == pl_id)?.tracks.len();
        if n == 0 {
            return None;
        }
        match self.s.order {
            Order::Default => (idx + 1 < n).then_some(idx + 1),
            Order::RepeatPlaylist => Some((idx + 1) % n),
            Order::RepeatTrack => Some(idx.min(n - 1)),
            Order::Random => {
                if n == 1 {
                    return Some(0);
                }
                loop {
                    let r = (self.rand() % n as u64) as usize;
                    if r != idx {
                        return Some(r);
                    }
                }
            }
            Order::ShuffleTracks => {
                // Avoid anything played recently in this playlist.
                let recent: HashSet<usize> = self
                    .history
                    .iter()
                    .rev()
                    .take(n.saturating_sub(1))
                    .filter(|(p, _)| *p == pl_id)
                    .map(|(_, i)| *i)
                    .collect();
                let free: Vec<usize> = (0..n).filter(|i| !recent.contains(i) && *i != idx).collect();
                if free.is_empty() {
                    Some((self.rand() % n as u64) as usize)
                } else {
                    Some(free[(self.rand() % free.len() as u64) as usize])
                }
            }
        }
    }

    fn sync_player(&mut self) {
        if let Some(s) = self.radio_lookup.as_ref().and_then(|rx| rx.try_recv().ok()) { self.tune(s); }
        if let Some((_id, err)) = self.player.take_error().filter(|(id, _)| self.playing.as_ref().is_some_and(|p| p.play_id == *id)) {
            if self.radio_connection.is_some() {
                if err.contains("HTTP error") {
                    if let Some(url) = &self.radio_url { self.radio_browser.mark_unavailable(url); }
                }
                self.radio_status = err.clone();
            }
            self.notify(err);
        }
        if self.radio_connection.is_some() {
            if let Some(p) = &self.playing {
                if let Some((id,pos)) = self.player.now() {
                    if id == p.play_id {
                        self.pending_start = None;
                        self.pos = pos;
                        self.radio_status = format!("Live · {}", p.track.title);
                    }
                } else if self.pending_start.is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
                    self.stop();
                    self.radio_status = "Station unavailable".into();
                }
            }
            return;
        }
        match self.player.now() {
            Some((id, pos)) => {
                self.pending_start = None;
                self.pos = pos;
                if self.playing.as_ref().map(|p| p.play_id) != Some(id) {
                    if let Some((pl_id, index, track)) = self.play_map.get(&id).cloned() {
                        self.history.push((pl_id, index));
                        if self.s.cursor_follows_playback {
                            if let Some(pi) = self.pl_index(pl_id) {
                                if pi == self.active {
                                    let pl = &mut self.playlists[pi];
                                    pl.sel.clear();
                                    pl.sel.insert(index);
                                    pl.focus = Some(index);
                                    self.scroll_to = Some(index);
                                }
                            }
                        }
                        self.playing = Some(Playing { play_id: id, pl_id, index, track });
                        self.next_for = None;
                        if self.stop_after_current {
                            // reached a new track even though we asked to stop: honour it next time
                        }
                    }
                }
            }
            None => {
                let starting = self.pending_start.is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                if !starting && self.playing.is_some() {
                    self.playing = None;
                    self.pos = 0.0;
                    self.stop_after_current = false;
                }
            }
        }
        // Queue the next track for gapless playback.
        if let Some(p) = &self.playing {
            if self.next_for != Some(p.play_id) {
                let (play_id, pl_id, index) = (p.play_id, p.pl_id, p.index);
                self.next_for = Some(play_id);
                let next = if self.stop_after_current { None } else { self.compute_next(pl_id, index) };
                let item = next.and_then(|ni| {
                    let pi = self.pl_index(pl_id)?;
                    let t = self.playlists[pi].tracks.get(ni)?.clone();
                    Some(self.alloc_play(pl_id, ni, t))
                });
                self.player.set_next(item);
            }
        }
    }

    fn play_pause(&mut self) {
        if self.playing.is_some() {
            self.player.set_paused(!self.player.paused());
        } else {
            self.play_selected_or_first();
        }
    }

    fn play_selected_or_first(&mut self) {
        let pi = self.active;
        let Some(pl) = self.playlists.get(pi) else { return };
        if pl.tracks.is_empty() {
            return;
        }
        let idx = pl.focus.or_else(|| pl.sel.iter().next().copied()).unwrap_or(0);
        self.play_at(pi, idx.min(pl.tracks.len() - 1));
    }

    fn cancel_radio(&mut self) {
        self.radio_lookup = None;
        if let Some(c) = self.radio_connection.take() { c.cancel(); }
        self.radio_status.clear();
        self.radio_url = None;
    }
    fn tune(&mut self, station: crate::radio::Station) {
        self.stop();
        let connection = match crate::radio::Connection::start(&station.url_resolved) {
            Ok(c) => c, Err(e) => { self.radio_status = e; return; }
        };
        let id = self.next_play_id;
        self.next_play_id += 1;
        let path = PathBuf::from(if station.codec.eq_ignore_ascii_case("MP3") {"radio.mp3"} else {"radio.aac"});
        self.player.play(PlayItem { id, path: path.clone(), radio: Some(connection.clone()), member: None, gain: 1.0 });
        self.radio_connection = Some(connection);
        self.radio_url = Some(station.url_resolved.clone());
        self.radio_status = format!("Connecting to {}…",station.name);
        self.playing = Some(Playing { play_id: id, pl_id: u64::MAX, index: 0, track: Track { path, title: station.name, artist: station.countrycode, ..Default::default() } });
        self.pending_start = Some(Instant::now());
    }

    fn stop(&mut self) {
        self.player.cancel_capture();
        self.identify_recording = None;
        self.identify_metadata = None;
        self.cancel_radio();
        self.player.stop();
        self.playing = None;
        self.pending_start = None;
        self.pos = 0.0;
    }

    fn next(&mut self) {
        let (pl_id, idx) = match &self.playing {
            Some(p) => (p.pl_id, p.index),
            None => return self.play_selected_or_first(),
        };
        let order = self.s.order;
        if order == Order::RepeatTrack {
            self.s.order = Order::Default;
        }
        let n = self.compute_next(pl_id, idx);
        self.s.order = order;
        match (n, self.pl_index(pl_id)) {
            (Some(n), Some(pi)) => self.play_at(pi, n),
            _ => self.stop(),
        }
    }

    fn prev(&mut self) {
        let Some(p) = &self.playing else { return self.play_selected_or_first() };
        let (pl_id, idx) = (p.pl_id, p.index);
        if self.pos > 3.0 {
            self.player.seek(0.0);
            return;
        }
        let Some(pi) = self.pl_index(pl_id) else { return };
        if matches!(self.s.order, Order::Random | Order::ShuffleTracks) {
            self.history.pop();
            if let Some((hp, hi)) = self.history.pop() {
                if let Some(hpi) = self.pl_index(hp) {
                    return self.play_at(hpi, hi);
                }
            }
        }
        let n = self.playlists[pi].tracks.len();
        let target = if idx > 0 {
            idx - 1
        } else if self.s.order == Order::RepeatPlaylist {
            n.saturating_sub(1)
        } else {
            0
        };
        self.play_at(pi, target);
    }

    /// Keep the playing index pointing at the same file after the playlist was edited.
    fn relocate_playing(&mut self, pi: usize) {
        let pl_id = self.playlists[pi].id;
        if let Some(p) = self.playing.as_mut() {
            if p.pl_id == pl_id {
                let tr = &self.playlists[pi].tracks;
                let found = tr
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.path == p.track.path)
                    .min_by_key(|(i, _)| i.abs_diff(p.index))
                    .map(|(i, _)| i);
                match found {
                    Some(i) => p.index = i,
                    None => p.index = p.index.min(tr.len().saturating_sub(1)),
                }
                if let Some(e) = self.play_map.get_mut(&p.play_id) {
                    e.1 = p.index;
                }
            }
        }
        self.next_for = None;
        self.dirty = true;
    }

    fn remove_selected(&mut self) {
        let pi = self.active;
        let pl = &mut self.playlists[pi];
        if pl.sel.is_empty() {
            return;
        }
        let first = *pl.sel.iter().next().unwrap();
        let sel = std::mem::take(&mut pl.sel);
        let mut i = 0;
        pl.tracks.retain(|_| {
            let keep = !sel.contains(&i);
            i += 1;
            keep
        });
        if !pl.tracks.is_empty() {
            let f = first.min(pl.tracks.len() - 1);
            pl.sel.insert(f);
            pl.focus = Some(f);
            pl.anchor = Some(f);
        } else {
            pl.focus = None;
            pl.anchor = None;
        }
        self.relocate_playing(pi);
    }

    fn crop_selected(&mut self) {
        let pi = self.active;
        let pl = &mut self.playlists[pi];
        let sel = std::mem::take(&mut pl.sel);
        let mut i = 0;
        pl.tracks.retain(|_| {
            let keep = sel.contains(&i);
            i += 1;
            keep
        });
        pl.sel = (0..pl.tracks.len()).collect();
        self.relocate_playing(pi);
    }

    fn sort_active(&mut self, col: &str, desc: bool) {
        let pi = self.active;
        let pl = &mut self.playlists[pi];
        let key = |t: &Track| -> String {
            match col {
                "artist" => format!("{}\u{1}{}\u{1}{:03}\u{1}{:04}", t.artist_album(), t.year(), t.disc, t.track_no),
                "no" => format!("{:03}{:04}", t.disc, t.track_no),
                "title" => t.title(),
                "dur" => format!("{:012.3}", t.duration),
                "codec" => t.codec.clone(),
                "bitrate" => format!("{:08}", t.bitrate),
                "year" => t.date.clone(),
                "genre" => t.genre.clone(),
                _ => t.path.to_string_lossy().into_owned(),
            }
        };
        pl.tracks.sort_by(|a, b| {
            let o = model::natord(&key(a), &key(b));
            if desc { o.reverse() } else { o }
        });
        pl.sel.clear();
        self.relocate_playing(pi);
    }

    fn send_library(&mut self, mut idx: Vec<usize>, mode: &str) {
        sort_for_album(&self.library, &mut idx);
        let tracks: Vec<Track> = idx.iter().map(|&i| self.library[i].clone()).collect();
        let pi = match mode {
            "add" => self.active,
            "new" => {
                let name = tracks
                    .first()
                    .map(|t| if t.album.is_empty() { t.group_artist().to_string() } else { t.album.clone() })
                    .unwrap_or_else(|| "New Playlist".into());
                let name = self.unique_name(&name);
                self.new_playlist(name)
            }
            _ => match self.playlists.iter().position(|p| p.name == LIB_PLAYLIST) {
                Some(i) => i,
                None => self.new_playlist(LIB_PLAYLIST),
            },
        };
        let start = if mode == "add" { self.playlists[pi].tracks.len() } else { 0 };
        let pl = &mut self.playlists[pi];
        if mode != "add" {
            pl.tracks.clear();
        }
        pl.tracks.extend(tracks);
        pl.sel.clear();
        self.relocate_playing(pi);
        self.active = pi;
        if mode == "play" {
            self.play_at(pi, start);
        }
    }

    fn request_art(&mut self, t: &Track) -> Option<TextureHandle> {
        let key = art::art_key(&t.path, &t.album);
        if let Some(v) = self.art.get(&key) {
            return v.clone();
        }
        if self.art_pending.insert(key.clone()) {
            let tx = self.job_tx.clone();
            let ctx = self.ctx.clone();
            let path = t.path.clone();
            std::thread::spawn(move || {
                let img = art::load(&path, 640);
                let _ = tx.send(Job::Art(key, img));
                ctx.request_repaint();
            });
        }
        None
    }

    fn update_title(&mut self) {
        let t = match &self.playing {
            Some(p) => format!("{} - {}  [{APP_TITLE}]", p.track.artist(), p.track.title()),
            None => format!("{APP_TITLE} - {APP_SUBTITLE}"),
        };
        if t != self.title {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(t.clone()));
            self.title = t;
        }
    }

    /// Carry out requests from MPRIS clients (media keys, desktop widgets), then report state.
    fn handle_mpris(&mut self) {
        let Some(m) = &self.mpris else { return };
        let cmds: Vec<mpris::Cmd> = m.cmds.try_iter().collect();
        for c in cmds {
            use mpris::Cmd;
            match c {
                Cmd::Raise => {
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                Cmd::Quit => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Cmd::PlayPause => self.play_pause(),
                Cmd::Play => {
                    if self.playing.is_some() {
                        self.player.set_paused(false);
                    } else {
                        self.play_selected_or_first();
                    }
                }
                Cmd::Pause => {
                    if self.playing.is_some() {
                        self.player.set_paused(true);
                    }
                }
                Cmd::Stop => self.stop(),
                Cmd::Next => self.next(),
                Cmd::Previous => self.prev(),
                Cmd::Seek(off) => {
                    if let Some(p) = &self.playing {
                        let dur = p.track.duration;
                        let t = (self.pos + off as f64 / 1e6).max(0.0);
                        if dur > 0.0 && t >= dur {
                            self.next();
                        } else {
                            self.player.seek(t);
                            self.pos = t;
                        }
                    }
                }
                Cmd::SetPosition(id, us) => {
                    if let Some(p) = &self.playing {
                        let t = us as f64 / 1e6;
                        if p.play_id == id && t >= 0.0 && t <= p.track.duration {
                            self.player.seek(t);
                            self.pos = t;
                        }
                    }
                }
                Cmd::Volume(v) => {
                    self.s.volume_db = mpris_volume_to_db(v);
                    self.player.set_volume(db_to_gain(self.s.volume_db));
                    self.dirty = true;
                }
                Cmd::Order(o) => {
                    self.s.order = o;
                    self.next_for = None; // re-pick the gapless follow-up under the new order
                    self.dirty = true;
                }
                Cmd::Open(path) => {
                    let id = self.playlists[self.active].id;
                    self.add_paths(AddTarget::Playlist(id), vec![path], true);
                }
            }
        }
        let status = match &self.playing {
            None => mpris::Status::Stopped,
            Some(_) if self.player.paused() => mpris::Status::Paused,
            Some(_) => mpris::Status::Playing,
        };
        let track = self.playing.as_ref().map(|p| (p.play_id, &p.track));
        let (pos, vol, order) = (self.pos, db_to_mpris_volume(self.s.volume_db), self.s.order);
        if let Some(m) = &mut self.mpris {
            m.update(status, track, pos, vol, order);
        }
    }

    fn handle_keys(&mut self) {
        if self.ctx.egui_wants_keyboard_input() {
            return;
        }
        let (keys, m) = self.ctx.input(|i| {
            let keys: Vec<Key> = i
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key { key, pressed: true, .. } => Some(*key),
                    _ => None,
                })
                .collect();
            (keys, i.modifiers)
        });
        for k in keys {
            let pl_len = self.playlists[self.active].tracks.len();
            match k {
                Key::Delete => self.remove_selected(),
                Key::Enter => self.play_selected_or_first(),
                Key::Space => self.play_pause(),
                Key::A if m.command => {
                    let pl = &mut self.playlists[self.active];
                    pl.sel = (0..pl.tracks.len()).collect();
                }
                Key::N if m.command => {
                    let n = self.unique_name("New Playlist");
                    self.active = self.new_playlist(n);
                }
                Key::O if m.command => self.pick("files"),
                Key::S if m.command => self.pick("save"),
                Key::P if m.command => self.show_prefs = true,
                Key::ArrowDown | Key::ArrowUp | Key::Home | Key::End | Key::PageDown | Key::PageUp
                    if pl_len > 0 =>
                {
                    let pl = &mut self.playlists[self.active];
                    let cur = pl.focus.unwrap_or(0) as isize;
                    let nxt = match k {
                        Key::ArrowDown => cur + 1,
                        Key::ArrowUp => cur - 1,
                        Key::PageDown => cur + 20,
                        Key::PageUp => cur - 20,
                        Key::Home => 0,
                        _ => pl_len as isize - 1,
                    }
                    .clamp(0, pl_len as isize - 1) as usize;
                    if m.shift {
                        let a = pl.anchor.unwrap_or(cur as usize);
                        pl.sel = (a.min(nxt)..=a.max(nxt)).collect();
                    } else {
                        pl.sel.clear();
                        pl.sel.insert(nxt);
                        pl.anchor = Some(nxt);
                    }
                    pl.focus = Some(nxt);
                    self.scroll_to = Some(nxt);
                }
                _ => {}
            }
        }
    }

    fn handle_drops(&mut self) {
        let mut dropped: Vec<PathBuf> =
            self.ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if let Some(rx) = &self.dnd_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    DndEvent::Hover(h) => self.dnd_hover = h,
                    DndEvent::Drop(paths) => {
                        self.dnd_hover = false;
                        dropped.extend(paths);
                    }
                }
            }
        }
        if !dropped.is_empty() {
            let id = self.playlists[self.active].id;
            self.add_paths(AddTarget::Playlist(id), dropped, false);
        }
    }
}

/// On Wayland, winit doesn't report dropped files, so listen for them ourselves.
fn start_wayland_dnd(cc: &eframe::CreationContext<'_>) -> Option<Receiver<DndEvent>> {
    use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
    let handle = cc.display_handle().ok()?;
    let RawDisplayHandle::Wayland(wl) = handle.as_raw() else { return None };
    let (tx, rx) = unbounded();
    let ctx = cc.egui_ctx.clone();
    // SAFETY: the wl_display belongs to the window, which lives as long as the app.
    unsafe {
        crate::wayland_dnd::start(wl.display.as_ptr(), tx, Box::new(move || ctx.request_repaint()));
    }
    Some(rx)
}

/// The volume slider's perceptual curve, as MPRIS' 0..1 volume.
fn db_to_mpris_volume(db: f32) -> f64 {
    if db <= -60.0 { 0.0 } else { 1.0 - (-(db as f64) / 60.0).powf(1.0 / 1.6) }
}

fn mpris_volume_to_db(v: f64) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0 { -60.0 } else { (-60.0 * (1.0 - v).powf(1.6)) as f32 }
}

pub fn db_to_gain(db: f32) -> f32 {
    if db <= -60.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

// ---------------------------------------------------------------------------------------------
// UI

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if let Some(result) = self.identify_metadata.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.identify_metadata = None;
            if let Some(title) = result {
                if self.identify_recording.take().is_some() {
                    self.player.cancel_capture();
                    self.identify_result = format!("Radio: {title}");
                    self.notify(self.identify_result.clone());
                }
            }
        }
        if self.identify_recording.is_some() {
            if self.playing.is_none() || self.player.paused() || self.identify_recording.is_some_and(|t| t.elapsed() > Duration::from_secs(30)) {
                self.player.cancel_capture();
                self.identify_recording = None;
                self.identify_result = "Identification stopped".into();
            } else if let Some((samples, rate)) = self.player.take_capture() {
                self.identify_recording = None;
                self.identify_result = "Identifying…".into();
                let (tx, rx) = crossbeam_channel::bounded(1);
                self.identify_rx = Some(rx);
                let ctx = self.ctx.clone();
                std::thread::spawn(move || { let _ = tx.send(crate::identify::identify(samples, rate)); ctx.request_repaint(); });
            }
            self.ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(result) = self.identify_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.identify_rx = None;
            self.identify_result = result.unwrap_or_else(|e| e);
            self.notify(self.identify_result.clone());
        }
        self.poll_jobs();
        self.sync_player();
        self.handle_mpris();
        self.handle_keys();
        self.handle_drops();
        self.update_title();
        if self.tree_dirty {
            self.tree = build_tree(&self.library, &self.lib_filter);
            self.tree_dirty = false;
        }
        let playing_now = self.playing.is_some() && !self.player.paused();
        if (self.s.show_spectrum || self.dance_frame.is_some()) && !self.vis_full {
            self.spectrum.update(&self.player, playing_now);
            if playing_now && self.spectrum.beat && !self.about_dancer_frames.is_empty() {
                if let Some(frame) = &mut self.dance_frame {
                    // Advance a quarter of the choreography on each musical attack.
                    let count = self.about_dancer_frames.len();
                    *frame = (*frame + count.div_ceil(4)) % count;
                }
            }
        }
        if self.s.show_vis || self.vis_full {
            self.vis.update(&self.player, playing_now, self.s.vis_mode);
        }
        if self.ctx.input(|i| i.key_pressed(Key::F11)) {
            self.set_vis_full(!self.vis_full);
        }
        if self.vis_full && self.ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.set_vis_full(false);
        }
        if self.vis_full {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(Color32::from_rgb(6, 6, 9)))
                .show(ui, |ui| self.fullscreen_vis(ui));
            if playing_now || !self.vis.idle() {
                self.ctx.request_repaint_after(Duration::from_millis(16));
            } else {
                self.ctx.request_repaint_after(Duration::from_millis(250));
            }
            return;
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::top("toolbar")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 6)))
            .show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status")
            .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 4)))
            .show(ui, |ui| self.status_bar(ui));
        if self.s.show_left {
            egui::Panel::left("left")
                .resizable(true)
                .default_size(280.0)
                .size_range(180.0..=600.0)
                .show(ui, |ui| self.left_panel(ui));
        }
        if self.s.show_vis {
            egui::Panel::bottom("vispanel")
                .resizable(true)
                .default_size(170.0)
                .size_range(60.0..=700.0)
                .frame(egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::same(6)))
                .show(ui, |ui| self.vis_panel(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal(|ui| { ui.selectable_value(&mut self.show_radio,false,"Playlists"); ui.selectable_value(&mut self.show_radio,true,"Radio"); });
            if self.show_radio {
                let previous = self.s.radio_favorites.len();
                let selected = self.radio_browser.ui(ui, &mut self.s.radio_favorites);
                if previous != self.s.radio_favorites.len() { self.dirty = true; }
                if let Some(station) = selected {
                    self.stop();
                    self.radio_status = format!("Connecting to {}…",station.name);
                    self.radio_lookup = Some(crate::radio::resolve(station,self.ctx.clone()));
                }
            } else { self.playlist_view(ui); }
        });

        self.windows(ui.ctx());

        // Drag & drop hint
        let hovering = self.dnd_hover || self.ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let r = self.ctx.content_rect();
            let p = self.ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            p.rect_filled(r, CornerRadius::ZERO, Color32::from_black_alpha(150));
            p.text(r.center(), Align2::CENTER_CENTER, "Drop to add to playlist", FontId::proportional(24.0), Color32::WHITE);
        }

        if self.dirty && self.last_save.elapsed() > Duration::from_secs(20) {
            self.save();
        }
        if playing_now || (self.s.show_spectrum && !self.spectrum.idle()) || (self.s.show_vis && !self.vis.idle()) {
            self.ctx.request_repaint_after(Duration::from_millis(16));
        } else if self.playing.is_some() || self.busy.is_some() || self.pending_start.is_some() {
            self.ctx.request_repaint_after(Duration::from_millis(250));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.cancel_radio();
        self.save();
    }
}

impl App {
    fn set_vis_full(&mut self, on: bool) {
        if self.vis_full != on {
            self.vis_full = on;
            self.last_pointer_move = Instant::now();
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
        }
    }

    fn vis_mode_menu(&mut self, ui: &mut egui::Ui, in_full: bool) {
        for m in VisMode::ALL {
            ui.radio_value(&mut self.s.vis_mode, m, m.label());
        }
        ui.separator();
        if in_full {
            if ui.button("Exit full screen").clicked() {
                self.set_vis_full(false);
            }
        } else {
            if ui.button("Full screen").clicked() {
                self.set_vis_full(true);
            }
            if ui.button("Hide visualizer").clicked() {
                self.s.show_vis = false;
            }
        }
    }

    fn vis_panel(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click());
        let p = ui.painter_at(rect);
        let vis = ui.visuals().clone();
        p.rect_filled(rect, CornerRadius::same(6), vis.extreme_bg_color);
        let inner = rect.shrink2(vec2(10.0, 8.0));
        self.vis.paint(&p, inner, self.s.vis_mode, &vis, false);
        if resp.hovered() {
            p.text(
                rect.right_top() + vec2(-8.0, 6.0),
                Align2::RIGHT_TOP,
                format!("{}  ·  double-click for full screen", self.s.vis_mode.label()),
                FontId::proportional(11.0),
                vis.weak_text_color(),
            );
        }
        if resp.double_clicked() {
            self.set_vis_full(true);
        }
        resp.context_menu(|ui| self.vis_mode_menu(ui, false));
    }

    fn fullscreen_vis(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let moved = ui.input(|i| i.pointer.delta() != Vec2::ZERO || i.pointer.any_pressed());
        if moved {
            self.last_pointer_move = Instant::now();
        }
        let idle = self.last_pointer_move.elapsed() > Duration::from_secs(3);
        if idle {
            ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        } else {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if ui.input(|i| i.key_pressed(Key::M)) {
            let i = VisMode::ALL.iter().position(|m| *m == self.s.vis_mode).unwrap_or(0);
            self.s.vis_mode = VisMode::ALL[(i + 1) % VisMode::ALL.len()];
        }
        let resp = ui.allocate_rect(rect, Sense::click());
        let mut visuals = egui::Visuals::dark();
        visuals.extreme_bg_color = Color32::from_rgb(6, 6, 9);

        let w = rect.width();
        let h = rect.height();
        let info_h = (h * 0.16).clamp(90.0, 180.0);
        let area = match self.s.vis_mode {
            VisMode::PeakMeter => Rect::from_center_size(
                pos2(rect.center().x, rect.top() + (h - info_h) * 0.5),
                vec2(w * 0.8, (h * 0.28).min(260.0)),
            ),
            _ => Rect::from_min_max(
                pos2(rect.left() + w * 0.05, rect.top() + h * 0.08),
                pos2(rect.right() - w * 0.05, rect.bottom() - info_h - 16.0),
            ),
        };
        let p = ui.painter_at(rect);
        self.vis.paint(&p, area, self.s.vis_mode, &visuals, true);

        // Now-playing strip.
        let info = Rect::from_min_max(pos2(rect.left() + w * 0.05, rect.bottom() - info_h), pos2(rect.right() - w * 0.05, rect.bottom() - 24.0));
        let track = self.playing.as_ref().map(|p| p.track.clone());
        let art = track.as_ref().and_then(|t| self.request_art(t));
        let p = ui.painter_at(rect);
        let art_side = info.height();
        let mut text_left = info.left();
        if let Some(tex) = &art {
            let r = Rect::from_min_size(info.min, Vec2::splat(art_side));
            egui::Image::new(tex).corner_radius(8).paint_at(ui, r);
            text_left = r.right() + 22.0;
        }
        let white = Color32::from_white_alpha(235);
        let dim = Color32::from_white_alpha(140);
        let title_sz = (art_side * 0.30).clamp(20.0, 44.0);
        match &track {
            Some(t) => {
                p.text(pos2(text_left, info.top() + 4.0), Align2::LEFT_TOP, t.title(), FontId::proportional(title_sz), white);
                let sub = if t.album.is_empty() { t.artist().to_string() } else { format!("{}  —  {}", t.artist(), t.album) };
                p.text(pos2(text_left, info.top() + title_sz + 14.0), Align2::LEFT_TOP, sub, FontId::proportional(title_sz * 0.55), dim);
                // progress
                let bar_y = info.bottom() - 6.0;
                let bar = Rect::from_min_max(pos2(text_left, bar_y - 2.0), pos2(info.right() - 120.0, bar_y + 2.0));
                p.rect_filled(bar, CornerRadius::same(2), Color32::from_white_alpha(28));
                let f = if t.duration > 0.0 { (self.pos / t.duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
                p.rect_filled(Rect::from_min_max(bar.min, pos2(bar.left() + bar.width() * f, bar.bottom())), CornerRadius::same(2), ACCENT);
                p.text(
                    pos2(info.right(), bar_y),
                    Align2::RIGHT_CENTER,
                    format!("{} / {}", fmt_time(self.pos), fmt_time(t.duration)),
                    FontId::proportional(title_sz * 0.45),
                    dim,
                );
            }
            None => {
                p.text(info.left_center(), Align2::LEFT_CENTER, format!("{APP_TITLE} — {APP_SUBTITLE}"), FontId::proportional(28.0), dim);
            }
        }
        if !idle {
            p.text(
                rect.right_top() + vec2(-20.0, 16.0),
                Align2::RIGHT_TOP,
                format!("{}   ·   M: change mode   ·   double-click / Esc: exit", self.s.vis_mode.label()),
                FontId::proportional(14.0),
                Color32::from_white_alpha(110),
            );
        }
        if resp.double_clicked() {
            self.set_vis_full(false);
        }
        resp.context_menu(|ui| self.vis_mode_menu(ui, true));
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                if ui.button("Add files…").clicked() {
                    self.pick("files");
                }
                if ui.button("Add folder…").clicked() {
                    self.pick("folder");
                }
                ui.separator();
                if ui.button("New playlist").clicked() {
                    let n = self.unique_name("New Playlist");
                    self.active = self.new_playlist(n);
                }
                if ui.button("Load playlist…").clicked() {
                    self.pick("open");
                }
                if ui.button("Save playlist…").clicked() {
                    self.pick("save");
                }
                ui.separator();
                if ui.button("Create desktop shortcut").clicked() {
                    match desktop::install(true) {
                        Ok(m) => self.notify(m),
                        Err(e) => self.notify(format!("Shortcut failed: {e}")),
                    }
                }
                if ui.button("Preferences").clicked() {
                    self.show_prefs = true;
                }
                ui.separator();
                if ui.button("Exit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("Edit", |ui| {
                if ui.button("Select all").clicked() {
                    let pl = &mut self.playlists[self.active];
                    pl.sel = (0..pl.tracks.len()).collect();
                }
                if ui.button("Remove").clicked() {
                    self.remove_selected();
                }
                if ui.button("Crop").clicked() {
                    self.crop_selected();
                }
                if ui.button("Clear").clicked() {
                    let pi = self.active;
                    self.playlists[pi].tracks.clear();
                    self.playlists[pi].sel.clear();
                    self.relocate_playing(pi);
                }
                if ui.button("Remove duplicates").clicked() {
                    let pi = self.active;
                    let mut seen = HashSet::new();
                    self.playlists[pi].tracks.retain(|t| seen.insert((t.path.clone(), t.member.clone())));
                    self.playlists[pi].sel.clear();
                    self.relocate_playing(pi);
                }
                if ui.button("Remove dead items").clicked() {
                    let pi = self.active;
                    self.playlists[pi].tracks.retain(|t| t.path.exists());
                    self.playlists[pi].sel.clear();
                    self.relocate_playing(pi);
                }
                ui.menu_button("Sort", |ui| {
                    for (label, key) in [
                        ("By artist / album", "artist"),
                        ("By title", "title"),
                        ("By file path", "path"),
                        ("By duration", "dur"),
                        ("By date", "year"),
                    ] {
                        if ui.button(label).clicked() {
                            self.sort_active(key, false);
                        }
                    }
                    if ui.button("Randomize").clicked() {
                        let pi = self.active;
                        let n = self.playlists[pi].tracks.len();
                        for i in (1..n).rev() {
                            let j = (self.rand() % (i as u64 + 1)) as usize;
                            self.playlists[pi].tracks.swap(i, j);
                        }
                        self.relocate_playing(pi);
                    }
                });
            });
            ui.menu_button("View", |ui| {
                ui.checkbox(&mut self.s.show_left, "Album list & art");
                ui.checkbox(&mut self.s.show_art, "Album art");
                ui.checkbox(&mut self.s.show_spectrum, "Toolbar spectrum");
                ui.checkbox(&mut self.s.show_vis, "Visualizer panel");
                ui.menu_button("Visualizer mode", |ui| {
                    for m in VisMode::ALL {
                        ui.radio_value(&mut self.s.vis_mode, m, m.label());
                    }
                });
                if ui.button("Full-screen visualizer   F11").clicked() {
                    self.set_vis_full(true);
                }
                ui.separator();
                ui.label(RichText::new("Playlist columns").weak());
                ui.checkbox(&mut self.s.col_codec, "Codec");
                ui.checkbox(&mut self.s.col_bitrate, "Bitrate");
                ui.checkbox(&mut self.s.col_year, "Date");
                ui.checkbox(&mut self.s.col_genre, "Genre");
                ui.separator();
                ui.label(RichText::new("Theme").weak());
                for (t, l) in [(ThemeChoice::System, "Follow system"), (ThemeChoice::Light, "Light"), (ThemeChoice::Dark, "Dark")] {
                    if ui.radio_value(&mut self.s.theme, t, l).changed() {
                        self.apply_theme();
                    }
                }
            });
            ui.menu_button("Playback", |ui| {
                if ui.button("Play / Pause").clicked() {
                    self.play_pause();
                }
                if ui.button("Stop").clicked() {
                    self.stop();
                }
                if ui.button("Previous").clicked() {
                    self.prev();
                }
                if ui.button("Next").clicked() {
                    self.next();
                }
                if ui.button("Random").clicked() {
                    let pi = self.active;
                    let n = self.playlists[pi].tracks.len();
                    if n > 0 {
                        let r = (self.rand() % n as u64) as usize;
                        self.play_at(pi, r);
                    }
                }
                ui.separator();
                ui.menu_button("Order", |ui| {
                    for o in Order::ALL {
                        if ui.radio_value(&mut self.s.order, o, o.label()).changed() {
                            self.next_for = None;
                        }
                    }
                });
                if ui.checkbox(&mut self.stop_after_current, "Stop after current").changed() {
                    self.next_for = None;
                }
                if ui.checkbox(&mut self.s.cursor_follows_playback, "Cursor follows playback").changed() {
                    self.dirty = true;
                }
                ui.menu_button("ReplayGain", |ui| {
                    for (m, l) in [(RgMode::Off, "None"), (RgMode::Track, "Track gain"), (RgMode::Album, "Album gain")] {
                        ui.radio_value(&mut self.s.replaygain, m, l);
                    }
                });
            });
            ui.menu_button("Library", |ui| {
                if ui.button("Rescan library").clicked() {
                    self.rescan_library();
                }
                if ui.button("Configure…").clicked() {
                    self.show_prefs = true;
                }
            });
            ui.menu_button("Help", |ui| {
                if ui.button("About").clicked() {
                    self.show_about = true;
                }
            });
        });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let paused = self.player.paused();
            if icon_button(ui, Icon::Stop, false, "Stop").clicked() {
                self.stop();
            }
            if icon_button(ui, Icon::Play, self.playing.is_some() && !paused, "Play").clicked() {
                if self.playing.is_some() && paused {
                    self.player.set_paused(false);
                } else if self.playing.is_none() {
                    self.play_selected_or_first();
                }
            }
            if icon_button(ui, Icon::Pause, paused && self.playing.is_some(), "Pause").clicked()
                && self.playing.is_some()
            {
                self.player.set_paused(!paused);
            }
            if icon_button(ui, Icon::Prev, false, "Previous").clicked() {
                self.prev();
            }
            if icon_button(ui, Icon::Next, false, "Next").clicked() {
                self.next();
            }
            if icon_button(ui, Icon::Random, false, "Random").clicked() {
                let pi = self.active;
                let n = self.playlists[pi].tracks.len();
                if n > 0 {
                    let r = (self.rand() % n as u64) as usize;
                    self.play_at(pi, r);
                }
            }
            ui.add_space(8.0);
            egui::ComboBox::from_id_salt("order")
                .selected_text(self.s.order.label())
                .width(130.0)
                .show_ui(ui, |ui| {
                    for o in Order::ALL {
                        if ui.selectable_value(&mut self.s.order, o, o.label()).changed() {
                            self.next_for = None;
                        }
                    }
                });
            ui.add_space(8.0);

            if ui.add_enabled(self.playing.is_some() && self.identify_recording.is_none() && self.identify_rx.is_none(), egui::Button::new("Identify")).on_hover_text("Send an audio fingerprint to Shazam").clicked() {
                self.player.start_capture();
                if let Some(url) = self.radio_url.clone() {
                    let (tx, rx) = crossbeam_channel::bounded(1);
                    self.identify_metadata = Some(rx);
                    let ctx = self.ctx.clone();
                    std::thread::spawn(move || { let _ = tx.send(crate::radio::song_metadata(&url)); ctx.request_repaint(); });
                }
                self.identify_recording = Some(Instant::now());
                self.identify_result = "Listening for 12 seconds…".into();
            }
            if !self.identify_result.is_empty() { ui.label("♪").on_hover_text(&self.identify_result); }

            // Right side: volume + spectrum, then seekbar fills the middle.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if self.s.show_spectrum {
                    let (rect, resp) = ui.allocate_exact_size(vec2(170.0, 28.0), Sense::click());
                    let p = ui.painter_at(rect);
                    p.rect_filled(rect, CornerRadius::same(4), ui.visuals().extreme_bg_color);
                    self.spectrum.paint(&p, rect.shrink2(vec2(4.0, 3.0)), ui.visuals(), false);
                    if resp.double_clicked() {
                        self.set_vis_full(true);
                    }
                    resp.on_hover_text("Double-click for the full-screen visualizer");
                }
                self.volume_slider(ui);
                if self.radio_status.is_empty() {
                    self.seekbar(ui);
                } else {
                    let width = ui.available_width().max(0.0);
                    ui.add_sized([width, 28.0], egui::Label::new(&self.radio_status).truncate())
                        .on_hover_text(&self.radio_status);
                }
            });
        });
    }

    fn volume_slider(&mut self, ui: &mut egui::Ui) {
        let (rect, resp) = ui.allocate_exact_size(vec2(110.0, 28.0), Sense::click_and_drag());
        let vis = ui.visuals().clone();
        let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 5.0));
        let frac = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        if let Some(p) = resp.interact_pointer_pos() {
            let f = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
            // Perceptual curve: more resolution near 0 dB.
            self.s.volume_db = -60.0 * (1.0 - f).powf(1.6);
            if self.s.volume_db < -59.5 {
                self.s.volume_db = -60.0;
            }
            self.player.set_volume(db_to_gain(self.s.volume_db));
        }
        let scroll = if resp.hovered() { ui.input(|i| i.smooth_scroll_delta.y) } else { 0.0 };
        if scroll != 0.0 {
            self.s.volume_db = (self.s.volume_db + scroll * 0.05).clamp(-60.0, 0.0);
            self.player.set_volume(db_to_gain(self.s.volume_db));
        }
        let f = 1.0 - (-(self.s.volume_db) / 60.0).powf(1.0 / 1.6);
        let _ = frac;
        let p = ui.painter();
        p.rect_filled(track, CornerRadius::same(3), vis.extreme_bg_color);
        let filled = Rect::from_min_max(track.min, pos2(track.left() + track.width() * f, track.bottom()));
        p.rect_filled(filled, CornerRadius::same(3), ACCENT.gamma_multiply(0.85));
        let knob = pos2(track.left() + track.width() * f, track.center().y);
        let r = if resp.hovered() || resp.dragged() { 7.0 } else { 6.0 };
        p.circle(knob, r, vis.widgets.inactive.bg_fill.gamma_multiply(1.0), vis.widgets.inactive.fg_stroke);
        p.circle_filled(knob, r - 2.5, ACCENT);
        let txt = if self.s.volume_db <= -60.0 { "Muted".to_string() } else { format!("{:.1} dB", self.s.volume_db) };
        resp.on_hover_text(format!("Volume: {txt}"));
    }

    fn seekbar(&mut self, ui: &mut egui::Ui) {
        let w = ui.available_width().max(80.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(w, 28.0), Sense::click_and_drag());
        let vis = ui.visuals().clone();
        let dur = self.playing.as_ref().map(|p| p.track.duration).unwrap_or(0.0);
        let track = Rect::from_center_size(rect.center(), vec2(rect.width() - 12.0, 6.0));
        let pos_of = |x: f32| (((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64) * dur;
        if dur > 0.0 {
            if resp.dragged() || resp.drag_started() {
                if let Some(p) = resp.interact_pointer_pos() {
                    self.seek_drag = Some(pos_of(p.x));
                }
            }
            if resp.drag_stopped() || resp.clicked() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let t = pos_of(p.x);
                    self.player.seek(t);
                    self.pos = t;
                }
                self.seek_drag = None;
            }
        }
        let shown = self.seek_drag.unwrap_or(self.pos);
        let f = if dur > 0.0 { (shown / dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let p = ui.painter();
        p.rect_filled(track, CornerRadius::same(3), vis.extreme_bg_color);
        if f > 0.0 {
            let filled = Rect::from_min_max(track.min, pos2(track.left() + track.width() * f, track.bottom()));
            p.rect_filled(filled, CornerRadius::same(3), ACCENT);
        }
        if dur > 0.0 {
            let knob = pos2(track.left() + track.width() * f, track.center().y);
            let r = if resp.hovered() || resp.dragged() { 7.5 } else { 6.0 };
            p.circle(knob, r, vis.widgets.inactive.bg_fill, vis.widgets.inactive.fg_stroke);
            p.circle_filled(knob, r - 2.5, ACCENT);
            if let Some(hp) = resp.hover_pos() {
                resp.on_hover_text_at_pointer(fmt_time(pos_of(hp.x)));
            }
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let left = match &self.playing {
                Some(p) => {
                    let t = &p.track;
                    let mut parts = vec![t.codec.clone()];
                    if t.bitrate > 0 {
                        parts.push(format!("{} kbps", t.bitrate));
                    }
                    if t.sample_rate > 0 {
                        parts.push(format!("{} Hz", t.sample_rate));
                    }
                    let ch = t.channels_str();
                    if !ch.is_empty() {
                        parts.push(ch);
                    }
                    if t.bits > 0 {
                        parts.push(format!("{} bit", t.bits));
                    }
                    parts.push(format!("{} / {}", fmt_time(self.pos), fmt_time(t.duration)));
                    let state = if self.player.paused() { "Paused" } else { "Playing" };
                    format!("{state}  |  {}", parts.join("  |  "))
                }
                None => "Stopped.".into(),
            };
            ui.label(left);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let pl = &self.playlists[self.active];
                let total: f64 = if pl.sel.len() > 1 {
                    pl.sel.iter().filter_map(|&i| pl.tracks.get(i)).map(|t| t.duration).sum()
                } else {
                    pl.total_duration()
                };
                let n = if pl.sel.len() > 1 { pl.sel.len() } else { pl.tracks.len() };
                let what = if pl.sel.len() > 1 { "selected" } else { "items" };
                ui.label(format!("{n} {what}  |  {}", fmt_long_time(total)));
                if let Some(b) = &self.busy {
                    ui.separator();
                    ui.spinner();
                    ui.label(b);
                } else if let Some((m, t)) = &self.status {
                    if t.elapsed() < Duration::from_secs(6) {
                        ui.separator();
                        ui.label(RichText::new(m).color(ACCENT));
                    }
                }
            });
        });
    }

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        let art_h = if self.s.show_art { ui.available_width().min(ui.available_height() * 0.55) } else { 0.0 };
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Album List").strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.small_button("⟳").on_hover_text("Rescan library").clicked() {
                    self.rescan_library();
                }
            });
        });
        let r = ui.add(
            egui::TextEdit::singleline(&mut self.lib_filter)
                .hint_text("Filter…")
                .desired_width(f32::INFINITY),
        );
        if r.changed() {
            self.tree_dirty = true;
        }
        ui.add_space(2.0);
        let list_h = (ui.available_height() - art_h - 8.0).max(60.0);
        let mut action: Option<(Vec<usize>, &'static str)> = None;
        egui::ScrollArea::vertical()
            .id_salt("albumlist")
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.library.is_empty() {
                    ui.add_space(8.0);
                    ui.label(RichText::new("Your library is empty.").weak());
                    if ui.button("Add music folder…").clicked() {
                        self.pick("libfolder");
                    }
                    return;
                }
                let all = egui::CollapsingHeader::new(format!("All Music ({})", self.library.len()))
                    .id_salt("all")
                    .default_open(true)
                    .show(ui, |ui| {
                        for (ai, a) in self.tree.iter().enumerate() {
                            let n: usize = a.albums.iter().map(|al| al.tracks.len()).sum();
                            let sel = self.lib_sel == Some((ai, None));
                            let resp = egui::CollapsingHeader::new(RichText::new(&a.name).color(if sel {
                                ACCENT
                            } else {
                                ui.visuals().text_color()
                            }))
                            .id_salt(("artist", &a.name))
                            .show(ui, |ui| {
                                for (bi, al) in a.albums.iter().enumerate() {
                                    let label = if al.year.is_empty() {
                                        al.name.clone()
                                    } else {
                                        format!("[{}] {}", al.year, al.name)
                                    };
                                    let r = ui.selectable_label(self.lib_sel == Some((ai, Some(bi))), label);
                                    if r.clicked() {
                                        self.lib_sel = Some((ai, Some(bi)));
                                        action = Some((al.tracks.clone(), "select"));
                                    }
                                    if r.double_clicked() {
                                        action = Some((al.tracks.clone(), "play"));
                                    }
                                    r.context_menu(|ui| {
                                        if ui.button("Play").clicked() {
                                            action = Some((al.tracks.clone(), "play"));
                                        }
                                        if ui.button("Add to current playlist").clicked() {
                                            action = Some((al.tracks.clone(), "add"));
                                        }
                                        if ui.button("Send to new playlist").clicked() {
                                            action = Some((al.tracks.clone(), "new"));
                                        }
                                    });
                                }
                            });
                            let all_tracks = || a.albums.iter().flat_map(|al| al.tracks.iter().copied()).collect::<Vec<_>>();
                            let hr = resp.header_response.on_hover_text(format!("{n} tracks"));
                            if hr.secondary_clicked() {
                                self.lib_sel = Some((ai, None));
                            }
                            hr.context_menu(|ui| {
                                if ui.button("Play").clicked() {
                                    action = Some((all_tracks(), "play"));
                                }
                                if ui.button("Send to Library Selection").clicked() {
                                    action = Some((all_tracks(), "select"));
                                }
                                if ui.button("Add to current playlist").clicked() {
                                    action = Some((all_tracks(), "add"));
                                }
                                if ui.button("Send to new playlist").clicked() {
                                    action = Some((all_tracks(), "new"));
                                }
                            });
                        }
                    });
                all.header_response.context_menu(|ui| {
                    if ui.button("Send all to new playlist").clicked() {
                        action = Some(((0..self.library.len()).collect(), "new"));
                    }
                });
            });
        if let Some((idx, mode)) = action {
            self.send_library(idx, mode);
        }
        if self.s.show_art {
            ui.add_space(4.0);
            ui.separator();
            let who = self.playing.as_ref().map(|p| p.track.clone()).or_else(|| {
                let pl = &self.playlists[self.active];
                pl.focus.and_then(|i| pl.tracks.get(i)).cloned()
            });
            let tex = who.as_ref().and_then(|t| self.request_art(t));
            let size = vec2(ui.available_width(), ui.available_width()).min(vec2(f32::INFINITY, ui.available_height()));
            let side = size.x.min(size.y).max(10.0);
            ui.vertical_centered(|ui| match tex {
                Some(tex) => {
                    let ts = tex.resolution_vec2();
                    let scale = (side / ts.x).min(side / ts.y);
                    ui.add(egui::Image::new(&tex).fit_to_exact_size(ts * scale).corner_radius(6));
                }
                None => {
                    let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(6), ui.visuals().extreme_bg_color);
                    if let Some(icon) = &self.icon_tex {
                        let r = Rect::from_center_size(rect.center(), Vec2::splat(side * 0.45));
                        p.image(icon.id(), r, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), Color32::from_white_alpha(60));
                    }
                }
            });
        }
    }

    fn playlist_tabs(&mut self, ui: &mut egui::Ui) {
        let mut remove: Option<usize> = None;
        let mut new_pl = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for i in 0..self.playlists.len() {
                if let Some((ri, name)) = &mut self.renaming {
                    if *ri == i {
                        let r = ui.add(egui::TextEdit::singleline(name).desired_width(120.0));
                        r.request_focus();
                        if r.lost_focus() || ui.input(|i| i.key_pressed(Key::Enter)) {
                            let n = name.trim().to_string();
                            if !n.is_empty() {
                                self.playlists[i].name = n;
                                self.dirty = true;
                            }
                            self.renaming = None;
                        }
                        continue;
                    }
                }
                let pl = &self.playlists[i];
                let is_playing = self.playing.as_ref().is_some_and(|p| p.pl_id == pl.id);
                let mut text = RichText::new(&pl.name);
                if is_playing {
                    text = text.color(ACCENT);
                }
                let r = ui.selectable_label(self.active == i, text);
                if r.clicked() {
                    self.active = i;
                }
                if r.double_clicked() {
                    self.renaming = Some((i, self.playlists[i].name.clone()));
                }
                r.context_menu(|ui| {
                    if ui.button("Rename").clicked() {
                        self.renaming = Some((i, self.playlists[i].name.clone()));
                    }
                    if ui.button("Remove playlist").clicked() {
                        remove = Some(i);
                    }
                    if ui.button("New playlist").clicked() {
                        new_pl = true;
                    }
                });
            }
            if ui.small_button("+").on_hover_text("New playlist").clicked() {
                new_pl = true;
            }
        });
        if new_pl {
            let n = self.unique_name("New Playlist");
            self.active = self.new_playlist(n);
        }
        if let Some(i) = remove {
            if self.playlists.len() > 1 {
                let id = self.playlists[i].id;
                self.playlists.remove(i);
                if self.playing.as_ref().is_some_and(|p| p.pl_id == id) {
                    self.next_for = None;
                    self.player.set_next(None);
                }
                self.active = self.active.min(self.playlists.len() - 1);
                self.dirty = true;
            } else {
                self.playlists[0].tracks.clear();
                self.relocate_playing(0);
            }
        }
    }

    fn playlist_view(&mut self, ui: &mut egui::Ui) {
        self.playlist_tabs(ui);
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.pl_filter)
                    .hint_text("Search playlist…")
                    .desired_width(220.0),
            );
            if !self.pl_filter.is_empty() && ui.small_button("✕").clicked() {
                self.pl_filter.clear();
            }
        });
        ui.add_space(2.0);

        let pi = self.active;
        let playing_idx = self
            .playing
            .as_ref()
            .filter(|p| p.pl_id == self.playlists[pi].id)
            .map(|p| p.index);
        let paused = self.player.paused();
        let needle = self.pl_filter.to_lowercase();
        let rows: Vec<usize> = {
            let pl = &self.playlists[pi];
            if needle.is_empty() {
                (0..pl.tracks.len()).collect()
            } else {
                (0..pl.tracks.len()).filter(|&i| pl.tracks[i].matches(&needle)).collect()
            }
        };

        if self.playlists[pi].tracks.is_empty() {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                if let Some(icon) = &self.icon_tex {
                    ui.add(egui::Image::new(icon).fit_to_exact_size(Vec2::splat(110.0)).tint(Color32::from_white_alpha(200)));
                }
                ui.add_space(10.0);
                ui.label(RichText::new(APP_TITLE).size(26.0).strong());
                ui.label(RichText::new(APP_SUBTITLE).italics().weak());
                ui.add_space(14.0);
                ui.label("Drop files or folders here, or");
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 200.0).max(0.0) / 2.0);
                    if ui.button("Add files…").clicked() {
                        self.pick("files");
                    }
                    if ui.button("Add folder…").clicked() {
                        self.pick("folder");
                    }
                });
            });
            return;
        }

        let row_h = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let s = self.s.clone();
        let mut clicked: Option<(usize, Modifiers)> = None;
        let mut dbl: Option<usize> = None;
        let mut ctx_action: Option<&'static str> = None;
        let mut sort: Option<&'static str> = None;
        let mut right_clicked: Option<usize> = None;
        let scroll_to = self.scroll_to.take().and_then(|i| rows.iter().position(|&r| r == i));
        let accent_text = ACCENT;

        let mut cols: Vec<(&'static str, &'static str, Column)> = vec![
            ("", "play", Column::exact(22.0)),
            ("Artist / album", "artist", Column::initial(240.0).at_least(60.0).clip(true).resizable(true)),
            ("#", "no", Column::initial(42.0).at_least(28.0).resizable(true)),
            ("Title / track artist", "title", Column::remainder().at_least(120.0).clip(true)),
        ];
        if s.col_codec {
            cols.push(("Codec", "codec", Column::initial(60.0).resizable(true).clip(true)));
        }
        if s.col_bitrate {
            cols.push(("Bitrate", "bitrate", Column::initial(64.0).resizable(true)));
        }
        if s.col_year {
            cols.push(("Date", "year", Column::initial(64.0).resizable(true).clip(true)));
        }
        if s.col_genre {
            cols.push(("Genre", "genre", Column::initial(90.0).resizable(true).clip(true)));
        }
        cols.push(("Duration", "dur", Column::initial(64.0).at_least(50.0)));

        let pl = &self.playlists[pi];
        let mut tb = TableBuilder::new(ui)
            .id_salt(("pl", pl.id, cols.len()))
            .striped(true)
            .resizable(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink([false, false]);
        for (_, _, c) in &cols {
            tb = tb.column(*c);
        }
        if let Some(r) = scroll_to {
            tb = tb.scroll_to_row(r, None);
        }
        tb.header(row_h + 2.0, |mut header| {
            for (name, key, _) in &cols {
                header.col(|ui| {
                    if !name.is_empty() {
                        let r = ui.add(egui::Label::new(RichText::new(*name).strong()).sense(Sense::click()).truncate());
                        if r.clicked() {
                            sort = Some(key);
                        }
                    }
                });
            }
        })
        .body(|body| {
            body.rows(row_h, rows.len(), |mut row| {
                let i = rows[row.index()];
                let t = &pl.tracks[i];
                let is_playing = playing_idx == Some(i);
                row.set_selected(pl.sel.contains(&i));
                let strong = |s: String| {
                    if is_playing { RichText::new(s).color(accent_text).strong() } else { RichText::new(s) }
                };
                for (_, key, _) in &cols {
                    row.col(|ui| {
                        match *key {
                            "play" => {
                                if is_playing {
                                    let r = ui.max_rect();
                                    let c = r.center();
                                    let p = ui.painter();
                                    if paused {
                                        for dx in [-3.0, 2.0] {
                                            p.rect_filled(
                                                Rect::from_min_size(pos2(c.x + dx, c.y - 4.5), vec2(2.5, 9.0)),
                                                CornerRadius::same(1),
                                                accent_text,
                                            );
                                        }
                                    } else {
                                        p.add(egui::Shape::convex_polygon(
                                            vec![pos2(c.x - 3.5, c.y - 5.0), pos2(c.x + 5.0, c.y), pos2(c.x - 3.5, c.y + 5.0)],
                                            accent_text,
                                            Stroke::NONE,
                                        ));
                                    }
                                }
                            }
                            "artist" => {
                                ui.add(egui::Label::new(strong(t.artist_album())).truncate().selectable(false));
                            }
                            "no" => {
                                let s = match (t.disc, t.track_no) {
                                    (_, 0) => String::new(),
                                    (d, n) if d > 1 => format!("{d}.{n:02}"),
                                    (_, n) => format!("{n:02}"),
                                };
                                ui.add(egui::Label::new(strong(s)).selectable(false));
                            }
                            "title" => {
                                let mut s = t.title();
                                if !t.album_artist.is_empty() && !t.artist.is_empty() && t.artist != t.album_artist {
                                    s = format!("{s} // {}", t.artist);
                                }
                                ui.add(egui::Label::new(strong(s)).truncate().selectable(false));
                            }
                            "codec" => {
                                ui.add(egui::Label::new(strong(t.codec.clone())).truncate().selectable(false));
                            }
                            "bitrate" => {
                                let s = if t.bitrate > 0 { t.bitrate.to_string() } else { String::new() };
                                ui.add(egui::Label::new(strong(s)).selectable(false));
                            }
                            "year" => {
                                ui.add(egui::Label::new(strong(t.date.clone())).truncate().selectable(false));
                            }
                            "genre" => {
                                ui.add(egui::Label::new(strong(t.genre.clone())).truncate().selectable(false));
                            }
                            "dur" => {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_space(6.0);
                                    ui.add(egui::Label::new(strong(fmt_time(t.duration))).selectable(false));
                                });
                            }
                            _ => {}
                        }
                    });
                }
                let resp = row.response();
                if resp.clicked() {
                    clicked = Some((i, resp.ctx.input(|inp| inp.modifiers)));
                }
                if resp.double_clicked() {
                    dbl = Some(i);
                }
                if resp.secondary_clicked() {
                    right_clicked = Some(i);
                }
                resp.context_menu(|ui| {
                    if ui.button("Play").clicked() {
                        ctx_action = Some("play");
                    }
                    if ui.button("Remove").clicked() {
                        ctx_action = Some("remove");
                    }
                    if ui.button("Crop").clicked() {
                        ctx_action = Some("crop");
                    }
                    ui.separator();
                    if ui.button("Send to new playlist").clicked() {
                        ctx_action = Some("newpl");
                    }
                    if ui.button("Open containing folder").clicked() {
                        ctx_action = Some("folder");
                    }
                    if ui.button("Properties").clicked() {
                        ctx_action = Some("props");
                    }
                });
            });
        });

        // Apply interactions after the table is drawn.
        let pl = &mut self.playlists[pi];
        if let Some(i) = right_clicked {
            if !pl.sel.contains(&i) {
                pl.sel.clear();
                pl.sel.insert(i);
                pl.anchor = Some(i);
            }
            pl.focus = Some(i);
        }
        if let Some((i, m)) = clicked {
            if m.shift {
                let a = pl.anchor.unwrap_or(i);
                let (lo, hi) = (a.min(i), a.max(i));
                if !m.command {
                    pl.sel.clear();
                }
                pl.sel.extend(rows.iter().copied().filter(|r| *r >= lo && *r <= hi));
            } else if m.command {
                if !pl.sel.remove(&i) {
                    pl.sel.insert(i);
                }
                pl.anchor = Some(i);
            } else {
                pl.sel.clear();
                pl.sel.insert(i);
                pl.anchor = Some(i);
            }
            pl.focus = Some(i);
        }
        if let Some(i) = dbl {
            self.play_at(pi, i);
        }
        if let Some(key) = sort {
            let st = ui.ctx().data_mut(|d| {
                let v: &mut (String, bool) = d.get_temp_mut_or_default(egui::Id::unique("sortstate"));
                v.1 = if v.0 == key { !v.1 } else { false };
                v.0 = key.to_string();
                v.1
            });
            if key != "play" {
                self.sort_active(key, st);
            }
        }
        match ctx_action {
            Some("play") => {
                if let Some(f) = self.playlists[pi].focus {
                    self.play_at(pi, f);
                }
            }
            Some("remove") => self.remove_selected(),
            Some("crop") => self.crop_selected(),
            Some("newpl") => {
                let tracks: Vec<Track> =
                    self.playlists[pi].sel.iter().filter_map(|&i| self.playlists[pi].tracks.get(i).cloned()).collect();
                let n = self.unique_name("New Playlist");
                let ni = self.new_playlist(n);
                self.playlists[ni].tracks = tracks;
                self.active = ni;
            }
            Some("folder") => {
                if let Some(t) = self.playlists[pi].focus.and_then(|f| self.playlists[pi].tracks.get(f)) {
                    if let Some(d) = t.path.parent() {
                        desktop::open_folder(d);
                    }
                }
            }
            Some("props") => {
                self.props = self.playlists[pi].focus.and_then(|f| self.playlists[pi].tracks.get(f)).cloned();
            }
            _ => {}
        }
    }

    fn windows(&mut self, ctx: &egui::Context) {
        // First-run: offer the desktop shortcut.
        if !self.s.asked_shortcut {
            if desktop::is_installed() {
                self.s.asked_shortcut = true;
            } else {
                let mut choice: Option<u8> = None;
                egui::Modal::new(egui::Id::unique("shortcut")).show(ctx, |ui| {
                    ui.set_max_width(380.0);
                    ui.horizontal(|ui| {
                        if let Some(icon) = &self.icon_tex {
                            ui.add(egui::Image::new(icon).fit_to_exact_size(Vec2::splat(56.0)));
                        }
                        ui.vertical(|ui| {
                            ui.label(RichText::new(format!("Welcome to {APP_TITLE}")).size(18.0).strong());
                            ui.label(RichText::new(APP_SUBTITLE).italics().weak());
                        });
                    });
                    ui.add_space(8.0);
                    ui.label("Would you like a shortcut so you can start it like any other app?");
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Menu + Desktop").strong()).clicked() {
                            choice = Some(2);
                        }
                        if ui.button("Menu only").clicked() {
                            choice = Some(1);
                        }
                        if ui.button("No thanks").clicked() {
                            choice = Some(0);
                        }
                    });
                });
                if let Some(c) = choice {
                    self.s.asked_shortcut = true;
                    self.dirty = true;
                    if c > 0 {
                        match desktop::install(c == 2) {
                            Ok(m) => self.notify(m),
                            Err(e) => self.notify(format!("Shortcut failed: {e}")),
                        }
                    }
                }
            }
        }

        if let Some(t) = self.props.clone() {
            let mut open = true;
            egui::Window::new("Properties")
                .open(&mut open)
                .default_width(460.0)
                .collapsible(false)
                .show(ctx, |ui| {
                    egui::Grid::new("props").num_columns(2).striped(true).spacing([16.0, 4.0]).show(ui, |ui| {
                        let rows = [
                            ("Title", t.title()),
                            ("Artist", t.artist.clone()),
                            ("Album artist", t.album_artist.clone()),
                            ("Album", t.album.clone()),
                            ("Date", t.date.clone()),
                            ("Genre", t.genre.clone()),
                            ("Track", if t.track_no > 0 { t.track_no.to_string() } else { String::new() }),
                            ("Disc", if t.disc > 0 { t.disc.to_string() } else { String::new() }),
                            ("Duration", fmt_time(t.duration)),
                            ("Codec", t.codec.clone()),
                            ("Bitrate", if t.bitrate > 0 { format!("{} kbps", t.bitrate) } else { String::new() }),
                            ("Sample rate", if t.sample_rate > 0 { format!("{} Hz", t.sample_rate) } else { String::new() }),
                            ("Channels", t.channels_str()),
                            ("Bits per sample", if t.bits > 0 { t.bits.to_string() } else { String::new() }),
                            ("ReplayGain (track)", t.rg_track.map(|g| format!("{g:+.2} dB")).unwrap_or_default()),
                            ("ReplayGain (album)", t.rg_album.map(|g| format!("{g:+.2} dB")).unwrap_or_default()),
                            ("File", t.path.display().to_string()),
                        ];
                        for (k, v) in rows {
                            ui.label(RichText::new(k).weak());
                            ui.add(egui::Label::new(v).wrap());
                            ui.end_row();
                        }
                    });
                });
            if !open {
                self.props = None;
            }
        }

        if self.show_prefs {
            let mut open = true;
            let mut rescan = false;
            egui::Window::new("Preferences")
                .open(&mut open)
                .default_width(480.0)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.heading("Media Library");
                    ui.label("Music folders:");
                    let mut remove = None;
                    for (i, f) in self.s.library_folders.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.small_button("✕").clicked() {
                                remove = Some(i);
                            }
                            ui.label(f.display().to_string());
                        });
                    }
                    if let Some(i) = remove {
                        self.s.library_folders.remove(i);
                        rescan = true;
                    }
                    ui.horizontal(|ui| {
                        if ui.button("Add folder…").clicked() {
                            self.pick("libfolder");
                        }
                        if ui.button("Rescan now").clicked() {
                            rescan = true;
                        }
                    });
                    ui.add_space(8.0);
                    ui.separator();
                    ui.heading("Playback");
                    ui.horizontal(|ui| {
                        ui.label("ReplayGain:");
                        for (m, l) in [(RgMode::Off, "None"), (RgMode::Track, "Track"), (RgMode::Album, "Album")] {
                            ui.radio_value(&mut self.s.replaygain, m, l);
                        }
                    });
                    ui.add(egui::Slider::new(&mut self.s.preamp_db, -15.0..=15.0).text("Preamp (dB)"));
                    ui.checkbox(&mut self.s.cursor_follows_playback, "Cursor follows playback");
                    ui.add_space(8.0);
                    ui.separator();
                    ui.heading("Display");
                    ui.horizontal(|ui| {
                        ui.label("Theme:");
                        for (t, l) in [(ThemeChoice::System, "System"), (ThemeChoice::Light, "Light"), (ThemeChoice::Dark, "Dark")] {
                            if ui.radio_value(&mut self.s.theme, t, l).changed() {
                                self.apply_theme();
                            }
                        }
                    });
                    if ui.add(egui::Slider::new(&mut self.s.ui_scale, 0.75..=2.0).text("Interface zoom")).drag_stopped() {
                        self.apply_theme();
                    }
                    ui.add_space(8.0);
                    ui.separator();
                    ui.heading("Desktop integration");
                    ui.horizontal(|ui| {
                        if ui.button("Create menu entry + desktop shortcut").clicked() {
                            match desktop::install(true) {
                                Ok(m) => self.notify(m),
                                Err(e) => self.notify(format!("Failed: {e}")),
                            }
                        }
                        if ui.button("Remove").clicked() {
                            let m = desktop::uninstall();
                            self.notify(m);
                        }
                    });
                });
            if rescan {
                self.rescan_library();
            }
            if !open {
                self.show_prefs = false;
                self.dirty = true;
                self.save();
            }
        }

        if self.show_about {
            let mut open = true;
            egui::Window::new("About")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        if let Some(frame) = self.dance_frame.and_then(|i| self.about_dancer_frames.get(i)) {
                            let (slot, _) = ui.allocate_exact_size(Vec2::splat(96.0), Sense::hover());
                            let resolution = frame.resolution_vec2();
                            let size = resolution * (slot.height() / resolution.y);
                            let center = slot.center();
                            egui::Image::new(frame).paint_at(ui, Rect::from_center_size(center, size));
                        } else if let Some(icon) = &self.icon_tex {
                            let response = ui.add(egui::Image::new(icon).fit_to_exact_size(Vec2::splat(96.0)).sense(egui::Sense::click()));
                            if response.clicked() {
                                self.about_logo_clicks = self.about_logo_clicks.saturating_add(1);
                                if self.about_logo_clicks >= 5 {
                                    self.dance_frame = Some(0);
                                    self.about_logo_clicks = 0;
                                }
                            }
                        }
                        ui.label(RichText::new(APP_TITLE).size(22.0).strong());
                        ui.label(RichText::new(APP_SUBTITLE).italics());
                        ui.label(format!("version {}", env!("CARGO_PKG_VERSION")));
                        ui.add_space(6.0);
                        ui.label("A native Linux audio player. No Wine required.");
                        ui.label(RichText::new("FLAC · MP3 · AAC · ALAC · Vorbis · WAV · AIFF").weak());
                        ui.add_space(10.0);
                        ui.label(RichText::new("Credits").strong());
                        ui.label("Mabec");
                    });
                });
            if !open {
                self.show_about = false;
                self.dance_frame = None;
                self.about_logo_clicks = 0;
            }
        }
    }
}
