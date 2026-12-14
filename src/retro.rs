//! In-process MIDI synthesis and SNES audio rendering.
use rustysynth::{MidiFile, MidiFileSequencer, SoundFont, Synthesizer, SynthesizerSettings};
use std::{path::Path, sync::Arc};

pub enum Retro {
    Midi {
        seq: MidiFileSequencer,
        file: Arc<MidiFile>,
        position: u64,
        end: u64,
    },
    Spc {
        apu: Box<gme_spc::spc_apu::SpcApu>,
        data: Vec<u8>,
        position: u64,
        end: u64,
    },
}
pub fn soundfont_path() -> std::path::PathBuf {
    dirs::data_dir()
        .unwrap_or_default()
        .join("foobar2001/soundfont.sf2")
}
impl Retro {
    pub fn open(path: &Path, member: Option<&str>) -> Result<Self, String> {
        let archive = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rsn"));
        let data = if archive {
            crate::rsn::read(path, member)?
        } else {
            std::fs::read(path).map_err(|e| e.to_string())?
        };
        if archive
            || path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("spc"))
        {
            let mut apu = Box::new(gme_spc::spc_apu::SpcApu::new());
            apu.init();
            apu.load_spc(&data).map_err(str::to_owned)?;
            let seconds = data
                .get(0xa9..0xac)
                .and_then(|b| std::str::from_utf8(b).ok())
                .and_then(|s| s.trim_matches('\0').trim().parse::<u64>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(180);
            Ok(Self::Spc {
                apu,
                data,
                position: 0,
                end: (seconds + 5) * 32000,
            })
        } else {
            let file = Arc::new(MidiFile::new(&mut &data[..]).map_err(|e| e.to_string())?);
            let sf_path = std::env::var_os("FOOBAR2001_SOUNDFONT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(soundfont_path);
            let mut sf_file = std::fs::File::open(&sf_path).map_err(|_| {
                format!(
                    "MIDI needs a SoundFont. Install an SF2 file at {}",
                    sf_path.display()
                )
            })?;
            let sf = Arc::new(SoundFont::new(&mut sf_file).map_err(|e| e.to_string())?);
            let synth = Synthesizer::new(&sf, &SynthesizerSettings::new(48000))
                .map_err(|e| e.to_string())?;
            let mut seq = MidiFileSequencer::new(synth);
            seq.play(&file, false);
            let end = ((file.get_length() + 2.0) * 48000.0) as u64;
            Ok(Self::Midi {
                seq,
                file,
                position: 0,
                end,
            })
        }
    }
    pub fn rate(&self) -> u32 {
        match self {
            Self::Midi { .. } => 48000,
            Self::Spc { .. } => 32000,
        }
    }
    pub fn render(&mut self, out: &mut Vec<f32>) -> Result<bool, String> {
        match self {
            Self::Midi {
                seq, position, end, ..
            } => {
                let n = (*end - (*position).min(*end)).min(1024) as usize;
                if n == 0 {
                    return Ok(false);
                }
                let mut l = [0.0; 1024];
                let mut r = [0.0; 1024];
                seq.render(&mut l[..n], &mut r[..n]);
                for i in 0..n {
                    out.extend([l[i], r[i]]);
                }
                *position += n as u64;
            }
            Self::Spc {
                apu, position, end, ..
            } => {
                let n = (*end - (*position).min(*end)).min(1024) as usize;
                if n == 0 {
                    return Ok(false);
                }
                let mut samples = [0i16; 2048];
                if let Some(e) = apu.play(n * 2, &mut samples[..n * 2]) {
                    return Err(e.into());
                }
                for (i, sample) in samples[..n * 2].iter().enumerate() {
                    let left = end.saturating_sub(*position + (i / 2) as u64);
                    let fade = (left as f32 / (5.0 * 32000.0)).min(1.0);
                    out.push(*sample as f32 / 32768.0 * fade);
                }
                *position += n as u64;
            }
        }
        Ok(true)
    }
    pub fn seek(&mut self, seconds: f64) -> Result<f64, String> {
        let rate = self.rate();
        let target = match self {
            Self::Midi {
                seq,
                file,
                position,
                end,
            } => {
                seq.play(file, false);
                *position = 0;
                ((seconds * rate as f64) as u64).min(*end)
            }
            Self::Spc {
                apu,
                data,
                position,
                end,
            } => {
                apu.init();
                apu.load_spc(data).map_err(str::to_owned)?;
                *position = 0;
                ((seconds * rate as f64) as u64).min(*end)
            }
        };
        let mut discard = Vec::with_capacity(2048);
        loop {
            let position = match self {
                Self::Midi { position, .. } | Self::Spc { position, .. } => *position,
            };
            if position >= target {
                return Ok(position as f64 / rate as f64);
            }
            discard.clear();
            if !self.render(&mut discard)? {
                return Ok(position as f64 / rate as f64);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn render_retro_fixture() {
        let Some(path) = std::env::var_os("FOOBAR2001_TEST_TRACK") else {
            return;
        };
        let path = Path::new(&path);
        let mut decoder = Retro::open(path, None).unwrap();
        let mut samples = vec![];
        for _ in 0..100 {
            if !decoder.render(&mut samples).unwrap() {
                break;
            }
        }
        assert!(samples.len() >= 2048);
        assert!(samples.iter().all(|v| v.is_finite()));
        if path.extension().unwrap().eq_ignore_ascii_case("mid") {
            assert!(samples.iter().any(|v| v.abs() > 0.001));
        }
        assert!((decoder.seek(0.1).unwrap() - 0.1).abs() < 0.04);
    }
}
