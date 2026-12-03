use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;

use libpulse_binding::context::{Context, FlagSet as ContextFlagSet, State as ContextState};
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};
use libpulse_binding::operation::{self, Operation};
use libpulse_binding::proplist::{Proplist, properties};
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::{
    FlagSet as StreamFlagSet, SeekMode, State as StreamState, Stream,
};

const SAMPLE_QUEUE_CAP: usize = 4;

struct SoundRequest {
    name: &'static str,
    wav_bytes: &'static [u8],
}

static SFX_TX: OnceLock<SyncSender<SoundRequest>> = OnceLock::new();

/// Plays a short uncompressed PCM WAV sound effect on the default output sink via
/// a lightweight PulseAudio/PipeWire playback stream. Non-blocking; drops requests
/// if the audio server is unavailable or the tiny playback queue is already full.
pub fn play_wav(name: &'static str, wav_bytes: &'static [u8]) {
    let tx = SFX_TX.get_or_init(spawn_worker);
    let _ = tx.try_send(SoundRequest { name, wav_bytes });
}

fn spawn_worker() -> SyncSender<SoundRequest> {
    let (tx, rx) = mpsc::sync_channel::<SoundRequest>(SAMPLE_QUEUE_CAP);
    let _ = thread::Builder::new()
        .name(String::from("amane-audio-sfx"))
        .spawn(move || {
            let mut conn: Option<SfxConnection> = None;

            while let Ok(req) = rx.recv() {
                // Drain any coalesced rapid triggers so we always play the latest sound.
                let mut latest = req;
                while let Ok(newer) = rx.try_recv() {
                    latest = newer;
                }

                let Some(wav) = parse_pcm_wav(latest.wav_bytes) else {
                    continue;
                };

                if !conn.as_ref().is_some_and(SfxConnection::ready) {
                    conn = SfxConnection::open();
                }

                let Some(active) = conn.as_mut() else {
                    continue;
                };

                if !active.play_pcm(latest.name, &wav, &rx) {
                    // Connection may have died mid-playback; reconnect on next trigger.
                    conn = None;
                }
            }
        });
    tx
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PcmWav<'a> {
    sample_rate: u32,
    channels: u8,
    format: Format,
    pcm: &'a [u8],
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBFORMAT_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBFORMAT_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

/// Returns `true` if `wav_bytes` contains a valid uncompressed PCM or IEEE-float WAV stream
/// supported by [`play_wav`].
pub fn is_valid_wav(wav_bytes: &[u8]) -> bool {
    parse_pcm_wav(wav_bytes).is_some()
}

fn parse_pcm_wav(bytes: &[u8]) -> Option<PcmWav<'_>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }

    let mut pos = 12;
    let mut spec: Option<(u32, u8, Format)> = None;
    let mut pcm: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = read_u32_le(bytes, pos + 4)? as usize;
        let data_start = pos + 8;
        let data_end = data_start.checked_add(chunk_size)?;
        if data_end > bytes.len() {
            return None;
        }

        match chunk_id {
            b"fmt " if chunk_size >= 16 => {
                let audio_format = read_u16_le(bytes, data_start)?;
                let channels = u8::try_from(read_u16_le(bytes, data_start + 2)?).ok()?;
                let sample_rate = read_u32_le(bytes, data_start + 4)?;
                let bits_per_sample = read_u16_le(bytes, data_start + 14)?;

                if channels == 0 || sample_rate == 0 {
                    return None;
                }

                let is_float = match audio_format {
                    WAVE_FORMAT_PCM => false,
                    WAVE_FORMAT_IEEE_FLOAT => true,
                    WAVE_FORMAT_EXTENSIBLE if chunk_size >= 40 => {
                        let subformat = bytes.get(data_start + 24..data_start + 40)?;
                        if subformat == SUBFORMAT_PCM {
                            false
                        } else if subformat == SUBFORMAT_IEEE_FLOAT {
                            true
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                };

                let format = match (is_float, bits_per_sample) {
                    (false, 8) => Format::U8,
                    (false, 16) => Format::S16le,
                    (false, 24) => Format::S24le,
                    (false, 32) => Format::S32le,
                    (true, 32) => Format::F32le,
                    _ => return None,
                };
                spec = Some((sample_rate, channels, format));
            }
            b"data" => {
                pcm = Some(&bytes[data_start..data_end]);
            }
            _ => {}
        }

        // RIFF chunks are padded to even byte offsets.
        pos = data_end.saturating_add(chunk_size & 1);
    }

    let (sample_rate, channels, format) = spec?;
    let pcm = pcm.filter(|data| !data.is_empty())?;
    Some(PcmWav {
        sample_rate,
        channels,
        format,
        pcm,
    })
}

struct SfxConnection {
    mainloop: Mainloop,
    context: Context,
}

impl SfxConnection {
    fn open() -> Option<Self> {
        let mainloop = Mainloop::new()?;
        let mut proplist = Proplist::new()?;
        let _ = proplist.set_str(properties::MEDIA_ROLE, "event");

        let mut context = Context::new_with_proplist(&mainloop, "amane-sfx", &proplist)?;
        context.connect(None, ContextFlagSet::NOFLAGS, None).ok()?;

        let mut conn = Self { mainloop, context };
        loop {
            if !conn.iterate(true) {
                return None;
            }
            match conn.context.get_state() {
                ContextState::Ready => return Some(conn),
                ContextState::Failed | ContextState::Terminated => return None,
                _ => {}
            }
        }
    }

    fn ready(&self) -> bool {
        self.context.get_state() == ContextState::Ready
    }

    fn iterate(&mut self, block: bool) -> bool {
        matches!(self.mainloop.iterate(block), IterateResult::Success(_))
    }

    fn wait<F: ?Sized>(&mut self, operation: Operation<F>) -> bool {
        while operation.get_state() == operation::State::Running {
            if !self.iterate(true) {
                return false;
            }
        }
        true
    }

    /// Opens a short-lived playback stream on the default sink, writes `wav.pcm`, and
    /// immediately re-triggers if another sound request arrives before playback finishes.
    /// Disconnects as soon as playback drains so PipeWire can suspend cleanly when idle.
    fn play_pcm(&mut self, name: &str, wav: &PcmWav<'_>, rx: &Receiver<SoundRequest>) -> bool {
        let spec = Spec {
            format: wav.format,
            channels: wav.channels,
            rate: wav.sample_rate,
        };
        if !spec.is_valid() {
            return true;
        }

        let Some(mut proplist) = Proplist::new() else {
            return true;
        };
        let _ = proplist.set_str(properties::MEDIA_ROLE, "event");

        let Some(mut stream) =
            Stream::new_with_proplist(&mut self.context, name, &spec, None, &mut proplist)
        else {
            return false;
        };

        if stream
            .connect_playback(None, None, StreamFlagSet::NOFLAGS, None, None)
            .is_err()
        {
            return false;
        }

        loop {
            match stream.get_state() {
                StreamState::Ready => break,
                StreamState::Failed | StreamState::Terminated => return false,
                _ => {
                    if !self.iterate(true) {
                        return false;
                    }
                }
            }
        }

        let mut current_pcm = wav.pcm;
        loop {
            if !self.write_all(&mut stream, current_pcm) {
                let _ = stream.disconnect();
                return false;
            }

            let drained = Rc::new(Cell::new(false));
            let done = Rc::clone(&drained);
            let drain_op = stream.drain(Some(Box::new(move |_| {
                done.set(true);
            })));

            let mut retrigger_pcm: Option<&'static [u8]> = None;
            while !drained.get() && drain_op.get_state() == operation::State::Running {
                // Check if another volume step arrived while draining so rapid taps feel instant.
                while let Ok(next_req) = rx.try_recv() {
                    if let Some(next_wav) = parse_pcm_wav(next_req.wav_bytes)
                        && next_wav.sample_rate == wav.sample_rate
                        && next_wav.channels == wav.channels
                        && next_wav.format == wav.format
                    {
                        retrigger_pcm = Some(next_wav.pcm);
                    }
                }
                if retrigger_pcm.is_some() {
                    break;
                }
                if !self.iterate(true) {
                    let _ = stream.disconnect();
                    return false;
                }
            }

            if let Some(next_pcm) = retrigger_pcm {
                let flush_op = stream.flush(None);
                if !self.wait(flush_op) {
                    let _ = stream.disconnect();
                    return false;
                }
                current_pcm = next_pcm;
                continue;
            }

            break;
        }

        let _ = stream.disconnect();
        true
    }

    fn write_all(&mut self, stream: &mut Stream, pcm: &[u8]) -> bool {
        let mut offset = 0;
        while offset < pcm.len() {
            let writable = stream.writable_size().unwrap_or(0);
            if writable == 0 {
                if !self.iterate(true) {
                    return false;
                }
                continue;
            }
            let end = (offset + writable).min(pcm.len());
            if stream
                .write(&pcm[offset..end], None, 0, SeekMode::Relative)
                .is_err()
            {
                return false;
            }
            offset = end;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_wav(channels: u16, sample_rate: u32, bits: u16, pcm: &[u8]) -> Vec<u8> {
        let block_align = channels * (bits / 8);
        let byte_rate = sample_rate * u32::from(block_align);
        let riff_size = 4 + (8 + 16) + (8 + pcm.len() as u32);
        let mut buf = Vec::new();
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        buf.extend_from_slice(pcm);
        buf
    }

    #[test]
    fn parse_pcm_wav_reads_valid_mono_s16_and_rejects_invalid_headers() {
        let pcm = [0x01u8, 0x02, 0x03, 0x04];
        let wav = build_wav(1, 44_100, 16, &pcm);
        let parsed = parse_pcm_wav(&wav).expect("valid wav");
        assert_eq!(parsed.sample_rate, 44_100);
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.format, Format::S16le);
        assert_eq!(parsed.pcm, &pcm);

        assert_eq!(parse_pcm_wav(b"not a wav"), None);
        assert_eq!(parse_pcm_wav(&build_wav(1, 44_100, 16, &[])), None);
    }

    #[test]
    fn parse_pcm_wav_accepts_wave_format_extensible_pcm() {
        let pcm = [0x10u8, 0x20, 0x30, 0x40];
        let mut buf = Vec::new();
        let riff_size = 4 + (8 + 40) + (8 + pcm.len() as u32);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&riff_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&40u32.to_le_bytes());
        buf.extend_from_slice(&WAVE_FORMAT_EXTENSIBLE.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // mono
        buf.extend_from_slice(&44_100u32.to_le_bytes());
        buf.extend_from_slice(&88_200u32.to_le_bytes());
        buf.extend_from_slice(&2u16.to_le_bytes());
        buf.extend_from_slice(&16u16.to_le_bytes());
        buf.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        buf.extend_from_slice(&16u16.to_le_bytes()); // valid bits
        buf.extend_from_slice(&4u32.to_le_bytes()); // channel mask
        buf.extend_from_slice(&SUBFORMAT_PCM);
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        buf.extend_from_slice(&pcm);

        let parsed = parse_pcm_wav(&buf).expect("extensible pcm wav");
        assert_eq!(parsed.sample_rate, 44_100);
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.format, Format::S16le);
        assert_eq!(parsed.pcm, &pcm);
    }
}
