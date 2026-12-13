//! MPRIS 2 (org.mpris.MediaPlayer2) on the session bus: media keys, desktop media widgets,
//! lock-screen controls and `playerctl` all talk to the player through this.
//!
//! D-Bus calls arrive on zbus' own thread and are forwarded to the UI loop as [`Cmd`]s
//! (with a repaint request so they are handled promptly). The UI loop reports its state
//! back through [`Mpris::update`]; a small worker thread turns changes into
//! `PropertiesChanged` / `Seeked` signals so the UI never blocks on the bus.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, unbounded};
use zbus::blocking::Connection;
use zbus::names::BusName;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

use crate::app::Order;
use crate::model::Track;

const OBJ_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const BUS_NAME: &str = "org.mpris.MediaPlayer2.foobar2001";
const NO_TRACK: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

/// A request from a D-Bus client, to be carried out by the UI loop.
#[derive(Debug, Clone)]
pub enum Cmd {
    Raise,
    Quit,
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    /// Relative seek in microseconds.
    Seek(i64),
    /// Absolute position (µs) within the track with this play id.
    SetPosition(u64, i64),
    /// 0.0 ..= 1.0
    Volume(f64),
    Order(Order),
    Open(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Status {
    #[default]
    Stopped,
    Playing,
    Paused,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Stopped => "Stopped",
            Status::Playing => "Playing",
            Status::Paused => "Paused",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
struct TrackInfo {
    play_id: u64,
    path: PathBuf,
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    genre: String,
    track_no: u32,
    disc: u32,
    length: f64,
    art_url: Option<String>,
}

#[derive(Default)]
struct State {
    status: Status,
    track: Option<TrackInfo>,
    pos: f64,
    pos_at: Option<Instant>,
    volume: f64,
    order: Order,
}

impl State {
    fn position_us(&self) -> i64 {
        let mut p = self.pos;
        if self.status == Status::Playing {
            if let Some(at) = self.pos_at {
                p += at.elapsed().as_secs_f64();
            }
        }
        if let Some(t) = &self.track {
            if t.length > 0.0 {
                p = p.min(t.length);
            }
        }
        (p.max(0.0) * 1e6) as i64
    }

    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let mut m = HashMap::new();
        let mut put = |k: &str, v: Value<'_>| {
            if let Ok(v) = OwnedValue::try_from(v) {
                m.insert(k.to_string(), v);
            }
        };
        let Some(t) = &self.track else {
            put("mpris:trackid", Value::from(ObjectPath::from_static_str_unchecked(NO_TRACK)));
            return m;
        };
        if let Ok(p) = ObjectPath::try_from(track_path(t.play_id)) {
            put("mpris:trackid", Value::from(p));
        }
        if t.length > 0.0 {
            put("mpris:length", Value::from((t.length * 1e6) as i64));
        }
        put("xesam:title", Value::from(t.title.clone()));
        if !t.artist.is_empty() {
            put("xesam:artist", Value::from(vec![t.artist.clone()]));
        }
        if !t.album.is_empty() {
            put("xesam:album", Value::from(t.album.clone()));
        }
        if !t.album_artist.is_empty() {
            put("xesam:albumArtist", Value::from(vec![t.album_artist.clone()]));
        }
        if !t.genre.is_empty() {
            put("xesam:genre", Value::from(vec![t.genre.clone()]));
        }
        if t.track_no > 0 {
            put("xesam:trackNumber", Value::from(t.track_no as i32));
        }
        if t.disc > 0 {
            put("xesam:discNumber", Value::from(t.disc as i32));
        }
        put("xesam:url", Value::from(file_url(&t.path)));
        if let Some(a) = &t.art_url {
            put("mpris:artUrl", Value::from(a.clone()));
        }
        m
    }

    fn loop_status(&self) -> &'static str {
        match self.order {
            Order::RepeatTrack => "Track",
            Order::RepeatPlaylist => "Playlist",
            _ => "None",
        }
    }

    fn shuffle(&self) -> bool {
        matches!(self.order, Order::Random | Order::ShuffleTracks)
    }
}

fn track_path(play_id: u64) -> String {
    format!("/org/foobar2001/track/{play_id}")
}

/// `file://` URL with everything outside the unreserved set percent-encoded.
fn file_url(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut s = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

fn url_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

// ---------------------------------------------------------------------------------------------

struct Shared {
    state: Mutex<State>,
    cmd: Sender<Cmd>,
    ctx: egui::Context,
}

impl Shared {
    fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
        self.ctx.request_repaint();
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Root(Arc<Shared>);

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {
        self.0.send(Cmd::Raise);
    }
    fn quit(&self) {
        self.0.send(Cmd::Quit);
    }
    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn identity(&self) -> String {
        "foobar 2001".into()
    }
    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        crate::desktop::APP_ID.into()
    }
    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        vec!["file".into()]
    }
    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        [
            "audio/flac", "audio/x-flac", "audio/mpeg", "audio/mp4", "audio/aac", "audio/x-m4a",
            "audio/ogg", "audio/x-vorbis+ogg", "audio/wav", "audio/x-wav", "audio/aiff",
            "audio/x-aiff", "audio/x-matroska", "audio/webm", "audio/x-mpegurl",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

struct Player(Arc<Shared>);

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn next(&self) {
        self.0.send(Cmd::Next);
    }
    fn previous(&self) {
        self.0.send(Cmd::Previous);
    }
    fn pause(&self) {
        self.0.send(Cmd::Pause);
    }
    fn play_pause(&self) {
        self.0.send(Cmd::PlayPause);
    }
    fn stop(&self) {
        self.0.send(Cmd::Stop);
    }
    fn play(&self) {
        self.0.send(Cmd::Play);
    }
    fn seek(&self, offset: i64) {
        self.0.send(Cmd::Seek(offset));
    }
    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let id = track_id.as_str().rsplit('/').next().and_then(|s| s.parse::<u64>().ok());
        if let Some(id) = id {
            self.0.send(Cmd::SetPosition(id, position));
        }
    }
    fn open_uri(&self, uri: String) {
        if let Some(p) = url_to_path(&uri) {
            self.0.send(Cmd::Open(p));
        }
    }

    #[zbus(property)]
    fn playback_status(&self) -> String {
        self.0.state().status.as_str().into()
    }
    #[zbus(property)]
    fn loop_status(&self) -> String {
        self.0.state().loop_status().into()
    }
    #[zbus(property)]
    fn set_loop_status(&mut self, v: String) {
        let order = match v.as_str() {
            "Track" => Order::RepeatTrack,
            "Playlist" => Order::RepeatPlaylist,
            _ => Order::Default,
        };
        self.0.state().order = order;
        self.0.send(Cmd::Order(order));
    }
    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn set_rate(&mut self, _v: f64) {}
    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.0.state().shuffle()
    }
    #[zbus(property)]
    fn set_shuffle(&mut self, v: bool) {
        let cur = self.0.state().order;
        let order = match (v, cur) {
            (true, Order::Random | Order::ShuffleTracks) | (false, Order::Default) => cur,
            (true, _) => Order::ShuffleTracks,
            (false, Order::Random | Order::ShuffleTracks) => Order::Default,
            (false, other) => other,
        };
        self.0.state().order = order;
        self.0.send(Cmd::Order(order));
    }
    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        self.0.state().metadata()
    }
    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.0.state().volume
    }
    #[zbus(property)]
    fn set_volume(&mut self, v: f64) {
        let v = v.clamp(0.0, 1.0);
        self.0.state().volume = v;
        self.0.send(Cmd::Volume(v));
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.0.state().position_us()
    }
    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }
    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.0.state().track.as_ref().is_some_and(|t| t.length > 0.0)
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------------------------

enum Note {
    /// These Player properties changed; `true` if the track changed (art must be looked up).
    Changed(Vec<&'static str>, bool),
    Seeked(i64),
}

pub struct Mpris {
    shared: Arc<Shared>,
    pub cmds: Receiver<Cmd>,
    notes: Sender<Note>,
    last_pos: f64,
    last_pos_at: Instant,
    /// A jump was seen at this time; `Seeked` goes out once the position has settled
    /// (right after a seek the engine can briefly still report the old position).
    seek_pending: Option<Instant>,
    /// What was last announced, to diff against. Kept apart from the shared state because
    /// property setters update that optimistically.
    sent_status: Status,
    sent_volume: f64,
    sent_order: Order,
}

impl Mpris {
    /// Register on the session bus. Returns `None` (after logging) if there is no bus.
    pub fn start(ctx: &egui::Context, volume: f64, order: Order) -> Option<Mpris> {
        let (cmd_tx, cmd_rx) = unbounded();
        let shared = Arc::new(Shared {
            state: Mutex::new(State { volume, order, ..Default::default() }),
            cmd: cmd_tx,
            ctx: ctx.clone(),
        });
        let conn = match Self::connect(&shared) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("foobar2001: MPRIS unavailable: {e}");
                return None;
            }
        };
        let (note_tx, note_rx) = unbounded::<Note>();
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("mpris".into())
            .spawn(move || signal_loop(conn, sh, note_rx))
            .ok()?;
        Some(Mpris {
            shared,
            cmds: cmd_rx,
            notes: note_tx,
            last_pos: 0.0,
            last_pos_at: Instant::now(),
            seek_pending: None,
            sent_status: Status::Stopped,
            sent_volume: volume,
            sent_order: order,
        })
    }

    fn connect(shared: &Arc<Shared>) -> zbus::Result<Connection> {
        let conn = zbus::blocking::connection::Builder::session()?
            .serve_at(OBJ_PATH, Root(shared.clone()))?
            .serve_at(OBJ_PATH, Player(shared.clone()))?
            .build()?;
        // A second running copy gets its own instance name, as the spec suggests.
        if conn.request_name(BUS_NAME).is_err() {
            conn.request_name(format!("{BUS_NAME}.instance{}", std::process::id()))?;
        }
        Ok(conn)
    }

    /// Report the player's state; call once per UI frame.
    pub fn update(&mut self, status: Status, track: Option<(u64, &Track)>, pos: f64, volume: f64, order: Order) {
        let mut changed = vec![];
        let mut new_track = false;
        let mut seeked = None;
        {
            let mut st = self.shared.state();
            let id = track.map(|(id, _)| id);
            if st.track.as_ref().map(|t| t.play_id) != id {
                st.track = track.map(|(play_id, t)| TrackInfo {
                    play_id,
                    path: t.path.clone(),
                    title: t.title(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    album_artist: t.album_artist.clone(),
                    genre: t.genre.clone(),
                    track_no: t.track_no,
                    disc: t.disc,
                    length: t.duration,
                    art_url: None,
                });
                changed.extend(["Metadata", "CanSeek"]);
                new_track = st.track.is_some();
                self.seek_pending = None;
            } else if status != Status::Stopped {
                // Same track: a jump that playback alone can't explain is a seek.
                let expected = self.last_pos
                    + if self.sent_status == Status::Playing { self.last_pos_at.elapsed().as_secs_f64() } else { 0.0 };
                if (pos - expected).abs() > 1.0 {
                    self.seek_pending = Some(Instant::now());
                } else if self.seek_pending.is_some_and(|t| t.elapsed().as_millis() >= 300) {
                    self.seek_pending = None;
                    seeked = Some((pos * 1e6) as i64);
                }
            }
            st.status = status;
            if self.sent_status != status {
                self.sent_status = status;
                changed.push("PlaybackStatus");
            }
            st.volume = volume;
            if (self.sent_volume - volume).abs() > 1e-4 {
                self.sent_volume = volume;
                changed.push("Volume");
            }
            st.order = order;
            if self.sent_order != order {
                let old = State { order: self.sent_order, ..Default::default() };
                self.sent_order = order;
                if st.loop_status() != old.loop_status() {
                    changed.push("LoopStatus");
                }
                if st.shuffle() != old.shuffle() {
                    changed.push("Shuffle");
                }
            }
            st.pos = pos;
            st.pos_at = Some(Instant::now());
        }
        self.last_pos = pos;
        self.last_pos_at = Instant::now();
        if !changed.is_empty() {
            let _ = self.notes.send(Note::Changed(changed, new_track));
        }
        if let Some(us) = seeked {
            let _ = self.notes.send(Note::Seeked(us));
        }
    }
}

fn signal_loop(conn: Connection, shared: Arc<Shared>, rx: Receiver<Note>) {
    for note in rx {
        match note {
            Note::Seeked(us) => {
                let _ = conn.emit_signal(None::<BusName<'_>>, OBJ_PATH, PLAYER_IFACE, "Seeked", &(us,));
            }
            Note::Changed(props, new_track) => {
                if new_track {
                    let (id, path) = {
                        let st = shared.state();
                        match &st.track {
                            Some(t) => (t.play_id, t.path.clone()),
                            None => continue,
                        }
                    };
                    // Art lookup can touch the disk; it's done here, then Metadata is re-sent.
                    let url = art_url(&path);
                    let mut st = shared.state();
                    if let Some(t) = st.track.as_mut().filter(|t| t.play_id == id) {
                        t.art_url = url;
                    }
                }
                let st = shared.state();
                let mut map: HashMap<&str, Value<'_>> = HashMap::new();
                for p in &props {
                    let v = match *p {
                        "Metadata" => Value::from(st.metadata()),
                        "PlaybackStatus" => Value::from(st.status.as_str()),
                        "Volume" => Value::from(st.volume),
                        "LoopStatus" => Value::from(st.loop_status()),
                        "Shuffle" => Value::from(st.shuffle()),
                        "CanSeek" => Value::from(st.track.as_ref().is_some_and(|t| t.length > 0.0)),
                        _ => continue,
                    };
                    map.insert(p, v);
                }
                drop(st);
                let _ = conn.emit_signal(
                    None::<BusName<'_>>,
                    OBJ_PATH,
                    "org.freedesktop.DBus.Properties",
                    "PropertiesChanged",
                    &(PLAYER_IFACE, map, Vec::<&str>::new()),
                );
            }
        }
    }
}

/// A URL for the track's cover: the image file beside it, or the embedded picture written
/// to a per-user runtime cache (MPRIS clients can only load art by URL).
fn art_url(track: &Path) -> Option<String> {
    if let Some(bytes) = crate::art::embedded(track) {
        let dir = dirs::runtime_dir().or_else(dirs::cache_dir)?.join("foobar2001-art");
        std::fs::create_dir_all(&dir).ok()?;
        // Named by content: one file per distinct cover, shared by the tracks that embed it.
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&bytes, &mut h);
        let ext = match bytes.get(..4) {
            Some([0x89, b'P', b'N', b'G']) => "png",
            Some([b'R', b'I', b'F', b'F']) => "webp",
            Some([b'G', b'I', b'F', _]) => "gif",
            _ => "jpg",
        };
        let file = dir.join(format!("{:016x}.{ext}", std::hash::Hasher::finish(&h)));
        if !file.exists() {
            std::fs::write(&file, &bytes).ok()?;
        }
        return Some(file_url(&file));
    }
    crate::art::folder_image(track).map(|p| file_url(&p))
}
