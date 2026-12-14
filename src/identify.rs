//! Recognition uses the ShazamIO fingerprint format and unofficial Shazam endpoint.
use std::{io::Write, process::{Command, Stdio}, time::{SystemTime, UNIX_EPOCH}};

pub fn identify(samples: Vec<f32>, rate: u32) -> Result<String, String> {
    if rate == 0 || samples.is_empty() { return Err("No audio to identify".into()); }
    let n = samples.len() * 16000 / rate as usize;
    let mut resampled = Vec::with_capacity(n);
    for i in 0..n {
        let position = i as f64 * rate as f64 / 16000.0;
        let index = position as usize;
        let fraction = (position - index as f64) as f32;
        let a = samples[index.min(samples.len() - 1)];
        let b = samples[(index + 1).min(samples.len() - 1)];
        resampled.push(((a + (b - a) * fraction).clamp(-1.0, 1.0) * 32767.0) as i16);
    }
    let fingerprint = crate::fingerprinting::algorithm::fingerprint_samples(&resampled);
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_millis();
    let request = serde_json::json!({"timezone":"Europe/Paris", "signature":{"uri":fingerprint.to_data_uri(),"samplems":fingerprint.duration_ms()},"timestamp":timestamp as u64,"context":{},"geolocation":{}}).to_string();
    let uuid = std::fs::read_to_string("/proc/sys/kernel/random/uuid").map_err(|e|e.to_string())?;
    let url = format!("https://amp.shazam.com/discovery/v5/en-US/GB/iphone/-/tag/{0}/{0}?sync=true&webv3=true&sampling=true&shazamapiversion=v3", uuid.trim());
    let mut child = Command::new("curl").args(["-q", "--fail", "--silent", "--show-error", "--max-time", "15", "--header", "Content-Type: application/json", "--header", "X-Shazam-Platform: IPHONE", "--header", "X-Shazam-AppVersion: 14.1.0", "--data-binary", "@-", "--", &url]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())?;
    child.stdin.take().ok_or("Could not send fingerprint")?.write_all(request.as_bytes()).map_err(|e|e.to_string())?;
    let result = child.wait_with_output().map_err(|e|e.to_string())?;
    if !result.status.success() { return Err("Recognition service unavailable".into()); }
    let data: serde_json::Value = serde_json::from_slice(&result.stdout).map_err(|e| e.to_string())?;
    let track = data.get("track").ok_or("No song recognized")?;
    let title = track["title"].as_str().ok_or("No song recognized")?;
    let artist = track["subtitle"].as_str().unwrap_or("Unknown artist");
    Ok(format!("{artist} — {title}"))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires network access and a public preview fixture"]
    fn recognizes_public_preview() {
        let bytes = std::fs::read("/tmp/foobar-preview.f32").unwrap();
        let samples = bytes.chunks_exact(4).map(|p| f32::from_le_bytes(p.try_into().unwrap())).collect();
        let result = super::identify(samples, 44100).unwrap();
        assert!(result.to_lowercase().contains("daft punk"), "{result}");
    }
    #[test]
    #[ignore = "requires network access to Shazam"]
    fn service_responds_to_synthetic_audio() {
        let result = super::identify(vec![0.0; 16000 * 12], 16000);
        assert_eq!(result.unwrap_err(), "No song recognized");
    }
}
