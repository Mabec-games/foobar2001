//! Radio Browser directory and cancellable live HTTP transport.
use serde::{Deserialize, Serialize};
use std::{
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex},
};

fn curl() -> Command {
    let mut c = Command::new("curl");
    c.args([
        "-q",
        "--fail",
        "--silent",
        "--location",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--connect-timeout",
        "6",
        "--user-agent",
        "foobar2001/0.9",
    ]);
    c
}

#[derive(Debug)]
pub struct Connection(Mutex<Child>);
impl Connection {
    pub fn start(url: &str) -> Result<Arc<Self>, String> {
        Self::start_inner(url, false)
    }
    fn start_inner(url: &str, check: bool) -> Result<Arc<Self>, String> {
        let mut command = curl();
        if check { command.args(["--max-time", "10"]); }
        let child = command
            .args(["--speed-limit", "1", "--speed-time", "12", "--", url])
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start curl: {e}"))?;
        Ok(Arc::new(Self(Mutex::new(child))))
    }
    pub fn reader(&self) -> Result<ChildStdout, String> {
        self.0
            .lock()
            .unwrap()
            .stdout
            .take()
            .ok_or_else(|| "Radio connection closed".into())
    }
    pub fn failure(&self) -> Option<String> {
        // EOF can arrive a moment before curl exits. Give it time to report HTTP failures.
        for _ in 0..20 {
            if let Some(status) = self.0.lock().unwrap().try_wait().ok().flatten() {
                return if status.success() {
                    Some("The station sent no playable audio.".into())
                } else if status.code() == Some(22) {
                    Some("Station unavailable (HTTP error).".into())
                } else if let Some(code) = status.code() {
                    Some(format!("Station connection failed (curl error {code})."))
                } else {
                    None
                };
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
    pub fn cancel(&self) {
        let mut c = self.0.lock().unwrap();
        let _ = c.kill();
        let _ = c.wait();
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Station {
    pub stationuuid: String,
    pub name: String,
    pub url_resolved: String,
    pub codec: String,
    pub hls: u8,
    pub countrycode: String,
}
#[derive(Deserialize)]
struct Country {
    name: String,
    iso_3166_1: String,
}
impl Country {
    fn display_name(&self) -> &str {
        if self.iso_3166_1 == "GB" {
            "United Kingdom"
        } else {
            &self.name
        }
    }

    fn matches_search(&self, query: &str) -> bool {
        self.display_name().to_lowercase().contains(query)
            || self.name.to_lowercase().contains(query)
            || (self.iso_3166_1 == "GB" && "england".contains(query))
    }
}
fn fetch<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, String> {
    for host in ["de1", "at1", "nl1"] {
        let url = format!("https://{host}.api.radio-browser.info/json/{path}");
        if let Ok(o) = curl()
            .args(["--max-time", "8", "--max-filesize", "16777216", "--", &url])
            .output()
        {
            if o.status.success() {
                if let Ok(v) = serde_json::from_slice(&o.stdout) {
                    return Ok(v);
                }
            }
        }
    }
    Err("Radio Browser is unavailable. Try again.".into())
}
enum ResultList {
    Countries(Vec<Country>),
    Stations(Vec<Station>),
}
#[derive(Default)]
pub struct Browser {
    countries: Vec<Country>,
    stations: Vec<Station>,
    country: String,
    country_search: String,
    query: String,
    favorites: bool,
    pending: Option<crossbeam_channel::Receiver<Result<ResultList, String>>>,
    message: String,
    started: bool,
    show_unavailable: bool,
    unavailable: std::collections::HashSet<String>,
    checked: std::collections::HashSet<String>,
    checks: Vec<(String, crossbeam_channel::Receiver<bool>)>,
}
impl Browser {
    pub fn mark_unavailable(&mut self, url: &str) {
        self.unavailable.insert(url.to_owned());
    }
    fn load(&mut self, ctx: &egui::Context, countries: bool) {
        let code = self.country.clone();
        let ctx = ctx.clone();
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.pending = Some(rx);
        self.message.clear();
        std::thread::spawn(move || {
            let result = if countries {
                fetch("countries?hidebroken=true").map(ResultList::Countries)
            } else {
                fetch(&format!(
                    "stations/bycountrycodeexact/{code}?hidebroken=true&order=name"
                ))
                .map(ResultList::Stations)
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }
    pub fn ui(&mut self, ui: &mut egui::Ui, favs: &mut Vec<Station>) -> Option<Station> {
        if !self.started {
            self.started = true;
            self.load(ui.ctx(), true);
        }
        if let Some(result) = self.pending.as_ref().and_then(|r| r.try_recv().ok()) {
            self.pending = None;
            match result {
                Ok(ResultList::Countries(mut countries)) => {
                    countries.sort_by_cached_key(|c| c.name.to_lowercase());
                    self.countries = countries;
                },
                Ok(ResultList::Stations(s)) => self.stations = s,
                Err(e) => self.message = e,
            }
        }
        self.checks.retain(|(url, rx)| {
            if let Ok(playable) = rx.try_recv() {
                self.checked.insert(url.clone());
                if playable { self.unavailable.remove(url); }
                else { self.unavailable.insert(url.clone()); }
                false
            } else { true }
        });
        let previous = self.country.clone();
        ui.horizontal(|ui| {
            let label = self
                .countries
                .iter()
                .find(|c| c.iso_3166_1 == self.country)
                .map(Country::display_name)
                .unwrap_or("Choose country");
            egui::ComboBox::from_id_salt("radio_country")
                .selected_text(label)
                .show_ui(ui, |ui| {
                    let search = ui.add(egui::TextEdit::singleline(&mut self.country_search)
                        .hint_text("Type a country name"));
                    search.request_focus();
                    let query = self.country_search.to_lowercase();
                    let mut selected = None;
                    egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                        for c in self.countries.iter().filter(|c| c.matches_search(&query)) {
                            if ui.selectable_label(self.country == c.iso_3166_1, c.display_name()).clicked() {
                                selected = Some(c.iso_3166_1.clone());
                            }
                        }
                    });
                    if let Some(country) = selected {
                        self.country = country;
                        self.country_search.clear();
                        ui.close();
                    }
                });
            ui.toggle_value(&mut self.favorites, "Favorites");
            ui.checkbox(&mut self.show_unavailable, "Show unavailable");
            if ui.button("Refresh checks").clicked() {
                self.checked.clear();
                self.unavailable.clear();
            }
            ui.add(egui::TextEdit::singleline(&mut self.query).hint_text("Find station"));
        });
        if previous != self.country {
            self.stations.clear();
            self.favorites = false;
            self.load(ui.ctx(), false);
        }
        if self.pending.is_some() {
            ui.spinner();
        }
        if !self.message.is_empty() {
            ui.label(&self.message);
            if ui.button("Retry").clicked() {
                self.load(ui.ctx(), self.country.is_empty());
            }
        }
        let mut selected = None;
        let mut toggle = None;
        let mut to_check = Vec::new();
        let query = self.query.to_lowercase();
        let list = if self.favorites {
            &*favs
        } else {
            &self.stations
        };
        let waiting = list.iter().filter(|s| s.hls == 0
            && matches!(s.codec.to_ascii_uppercase().as_str(), "MP3" | "AAC" | "AAC+")
            && s.name.to_lowercase().contains(&query)
            && !self.checked.contains(&s.url_resolved)).count();
        if waiting > 0 && !self.show_unavailable {
            ui.label(format!("Checking stations… {waiting} remaining"));
        }
        for s in list.iter().filter(|s| s.hls == 0
            && matches!(s.codec.to_ascii_uppercase().as_str(), "MP3" | "AAC" | "AAC+")
            && s.name.to_lowercase().contains(&query)) {
            if !self.checked.contains(&s.url_resolved)
                && !self.checks.iter().any(|(url, _)| url == &s.url_resolved)
                && !to_check.iter().any(|(url, _): &(String, String)| url == &s.url_resolved)
                && self.checks.len() + to_check.len() < 8 {
                to_check.push((s.url_resolved.clone(), s.codec.clone()));
            }
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            for s in list
                .iter()
                .filter(|s| s.name.to_lowercase().contains(&query))
                .filter(|s| self.show_unavailable || (self.checked.contains(&s.url_resolved) && !self.unavailable.contains(&s.url_resolved)))
            {
                ui.horizontal(|ui| {
                    let saved = favs.iter().any(|f| f.stationuuid == s.stationuuid);
                    if ui.small_button(if saved { "★" } else { "☆" }).clicked() {
                        toggle = Some((s.clone(), saved));
                    }
                    let direct = s.hls == 0
                        && matches!(
                            s.codec.to_ascii_uppercase().as_str(),
                            "MP3" | "AAC" | "AAC+"
                        );
                    if ui
                        .add_enabled(direct, egui::Button::new(&s.name))
                        .on_disabled_hover_text("Requires another stream format")
                        .clicked()
                    {
                        selected = Some(s.clone());
                    }
                    ui.weak(&s.codec);
                    if self.unavailable.contains(&s.url_resolved) { ui.weak("Unavailable"); }
                });
            }
        });
        for (url, codec) in to_check {
            let (tx, rx) = crossbeam_channel::bounded(1);
            let address = url.clone();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let playable = Connection::start_inner(&address, true)
                    .and_then(|connection| {
                        let item = crate::audio::PlayItem {
                            id: 0, path: if codec.eq_ignore_ascii_case("MP3") { "radio.mp3".into() } else { "radio.aac".into() },
                            radio: Some(connection.clone()), member: None, gain: 1.0,
                        };
                        let result = crate::audio::probe_radio(&item);
                        connection.cancel();
                        result
                    }).is_ok();
                let _ = tx.send(playable);
                ctx.request_repaint();
            });
            self.checks.push((url, rx));
        }
        if let Some((s, saved)) = toggle {
            if saved {
                favs.retain(|f| f.stationuuid != s.stationuuid)
            } else {
                favs.push(s);
            }
        }
        selected
    }
}

pub fn resolve(station: Station, ctx: egui::Context) -> crossbeam_channel::Receiver<Station> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        let id = &station.stationuuid;
        let station = if id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            let fresh = fetch::<Vec<Station>>(&format!("stations/byuuid/{id}"))
                .ok()
                .and_then(|v| v.into_iter().next());
            let click = format!("url/{id}");
            if tx.send(fresh.unwrap_or(station)).is_ok() {
                ctx.request_repaint();
                let _ = fetch::<serde_json::Value>(&click);
            }
            return;
        } else {
            station
        };
        let _ = tx.send(station);
        ctx.request_repaint();
    });
    rx
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires localhost sockets and fixture server"]
    fn station_checks_decode_audio_and_reject_missing_streams() {
        let base = std::env::var("FOOBAR_RADIO_FIXTURE").unwrap();
        for (path, expected) in [("check.mp3", true), ("missing.mp3", false)] {
            let connection = super::Connection::start_inner(&format!("{base}/{path}"), true).unwrap();
            let item = crate::audio::PlayItem {
                id: 0, path: "radio.mp3".into(), radio: Some(connection.clone()),
                member: None, gain: 1.0,
            };
            assert_eq!(crate::audio::probe_radio(&item).is_ok(), expected);
            connection.cancel();
        }
    }

    #[test]
    #[ignore = "requires localhost sockets"]
    fn stop_interrupts_stalled_read() {
        use std::{io::Read, net::TcpListener, time::Duration};
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let connection = super::Connection::start(&format!("http://{}", server.local_addr().unwrap())).unwrap();
        let _socket = server.accept().unwrap();
        let mut reader = connection.reader().unwrap();
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(reader.read(&mut [0])).unwrap());
        connection.cancel();
        assert_eq!(result.recv_timeout(Duration::from_secs(1)).unwrap().unwrap(),0);
    }
}

/// Fetch the next ICY song title from a station that advertises timed metadata.
pub fn song_metadata(url: &str) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};
    let mut child = curl().args(["--max-time", "12", "--include", "--header", "Icy-MetaData: 1", "--", url]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let result = (|| {
        let mut reader = BufReader::new(child.stdout.take()?);
        let mut interval = None;
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).ok()? == 0 { return None; }
            if line == "\r\n" || line == "\n" {
                if interval.is_some() { break; }
                continue;
            }
            if line.starts_with("HTTP/") { interval = None; }
            if let Some((key,value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("icy-metaint") { interval = value.trim().parse::<usize>().ok().filter(|n| *n <= 8_000_000); }
            }
        }
        let mut remaining = interval?;
        let mut buffer = [0u8; 8192];
        while remaining > 0 {
            let n = remaining.min(buffer.len());
            reader.read_exact(&mut buffer[..n]).ok()?;
            remaining -= n;
        }
        let mut length = [0u8; 1];
        reader.read_exact(&mut length).ok()?;
        let mut metadata = vec![0u8; length[0] as usize * 16];
        reader.read_exact(&mut metadata).ok()?;
        let text = String::from_utf8_lossy(&metadata);
        let title = text.split("StreamTitle='").nth(1)?.split("';").next()?.trim();
        if title.is_empty() { None } else { Some(title.to_owned()) }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
