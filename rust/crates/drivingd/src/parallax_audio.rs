//! Optional Parallax V4 microphone input. Keep only in-memory 16 kHz mono
//! samples; send pooled log-mel features after masking system alert sounds.
use std::collections::VecDeque;

const WIN: usize = 400;
const HOP: usize = 160;
const FRAMES: usize = 160;
const NEED: usize = WIN + HOP * (FRAMES - 1);
const STEP: u64 = 100_000_000;
type Mel = [f64; 64];

struct Spectrum {
    hann: [f64; WIN],
    twiddle: [(f64, f64); 256],
    bank: [Vec<(usize, f64)>; 64],
}

impl Spectrum {
    fn new() -> Self {
        use std::f64::consts::TAU;
        let mel = |f: f64| (1. + f / 700.).log10();
        let points: [f64; 66] = std::array::from_fn(|i| {
            700. * (10f64.powf(mel(50.) + (mel(8000.) - mel(50.)) * i as f64 / 65.) - 1.)
        });
        Self {
            hann: std::array::from_fn(|i| 0.5 - 0.5 * (TAU * i as f64 / 399.).cos()),
            twiddle: std::array::from_fn(|i| (-TAU * i as f64 / 512.).sin_cos()),
            bank: std::array::from_fn(|i| {
                let (lo, mid, hi) = (points[i], points[i + 1], points[i + 2]);
                (0..=256)
                    .filter_map(|k| {
                        let f = k as f64 * 16000. / 512.;
                        let weight = ((f - lo) / (mid - lo)).min((hi - f) / (hi - mid));
                        (weight > 0.).then_some((k, weight))
                    })
                    .collect()
            }),
        }
    }

    fn frame(&self, pcm: &[i16]) -> Mel {
        // Zero-padded radix-2 FFT, real input, only the positive half is used.
        let mut bins = [(0., 0.); 512];
        for (i, (&value, &window)) in pcm.iter().zip(&self.hann).enumerate() {
            bins[i.reverse_bits() >> (usize::BITS - 9)].0 = f64::from(value) / 32768. * window;
        }
        for stage in 1..=9 {
            let len = 1 << stage;
            for group in bins.chunks_exact_mut(len) {
                let (left, right) = group.split_at_mut(len / 2);
                for (k, (a, b)) in left.iter_mut().zip(right).enumerate() {
                    let (s, c) = self.twiddle[k * (512 / len)];
                    let (x, y) = (b.0 * c - b.1 * s, b.0 * s + b.1 * c);
                    *b = (a.0 - x, a.1 - y);
                    *a = (a.0 + x, a.1 + y);
                }
            }
        }
        std::array::from_fn(|i| {
            let power: f64 = self.bank[i]
                .iter()
                .map(|&(k, w)| {
                    let (a, b) = bins[k];
                    (a * a + b * b) * w
                })
                .sum();
            (power + 1e-9).ln()
        })
    }
}

#[derive(Default)]
struct Audio {
    pcm: Vec<i16>,
    last: u64,
    features: VecDeque<Mel>,
    alert: u16,
    onset: u64,
    finished: VecDeque<(u64, u64)>,
}

impl Audio {
    fn interval(&self, now: u64) -> Option<(u64, u64)> {
        let (duration, once) = match self.alert {
            1..=3 | 9 => (1000, true),
            4 | 5 | 11 => (536, false),
            6 => (750, true),
            7 | 8 => (750, false),
            _ => return None,
        };
        let end = self.onset.saturating_add(duration * 1_000_000);
        let end = if once { end } else { end.max(now) };
        Some((
            self.onset.saturating_sub(STEP),
            end.saturating_add(4 * STEP),
        ))
    }

    fn alert(&mut self, time: u64, value: u16) {
        if value != self.alert {
            if let Some(interval) = self.interval(time) {
                if self.finished.len() == 8 {
                    self.finished.pop_front();
                }
                self.finished.push_back(interval);
            }
            self.alert = value;
            self.onset = time;
        }
    }

    fn reset(&mut self) {
        self.last = 0;
        self.pcm.clear();
        self.features.clear();
    }

    fn push(&mut self, time: u64, bytes: &[u8]) {
        if time < self.last || time - self.last > STEP {
            self.reset();
        }
        self.last = time;
        let count = bytes.len() / 2;
        // Window ends are anchored at the newest sample. A partial hop
        // shifts the entire grid. Otherwise retain only windows still in range.
        if count % HOP != 0 {
            self.features.clear();
        } else {
            // Several packets may arrive before fill(). Evict by PCM position,
            // including any windows we have yet to compute.
            let previous = (self.pcm.len() + HOP).saturating_sub(WIN) / HOP;
            let evict = (previous + count / HOP).saturating_sub(FRAMES);
            self.features.drain(..evict.min(self.features.len()));
        }
        let discard = (self.pcm.len() + count).saturating_sub(NEED);
        self.pcm.drain(..discard);
        self.pcm.extend(
            bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]])),
        );
    }

    fn fill(&mut self, now: u64, sample: &mut [f32]) {
        if self.pcm.len() < WIN || now < self.last || now - self.last > 150_000_000 {
            return;
        }
        static SPECTRUM: std::sync::OnceLock<Spectrum> = std::sync::OnceLock::new();
        let spectrum = SPECTRUM.get_or_init(Spectrum::new);
        let count = 1 + (self.pcm.len() - WIN) / HOP;
        let start = (self.pcm.len() - WIN) % HOP;
        for i in self.features.len()..count {
            self.features
                .push_back(spectrum.frame(&self.pcm[start + i * HOP..][..WIN]));
        }
        // Warm the cache incrementally but expose no partial audio window.
        if count < FRAMES {
            return;
        }
        let intervals = self.finished.iter().copied().chain(self.interval(now));
        let frames = self.features.make_contiguous();
        for (step, group) in frames.chunks_exact(10).enumerate() {
            let hi = self.last.saturating_sub((15 - step as u64) * STEP);
            let lo = hi.saturating_sub(125_000_000);
            if intervals.clone().any(|(a, b)| a < hi && b > lo) {
                continue;
            }
            sample[8459 + step] = 1.;
            let offset = 6411 + 128 * step;
            for k in 0..64 {
                sample[offset + k] = (group.iter().map(|row| row[k]).sum::<f64>() / 10.) as f32;
                sample[offset + 64 + k] = group
                    .iter()
                    .map(|row| row[k])
                    .fold(f64::NEG_INFINITY, f64::max)
                    as f32;
            }
        }
    }
}

use openpilot_cereal::log_capnp::event;
use openpilot_msgq::Subscriber;
use std::time::Duration;

const MAX_NORMAL_MESSAGES: usize = 32;
// 256 KiB msgq rings hold at most ~150 rawAudioData frames; cap overflow drain
// so a runaway producer still cannot starve the camera loop.
const MAX_OVERFLOW_DRAIN: usize = 2048;

fn drain_discard(receive: &mut impl FnMut() -> Option<Option<Vec<u8>>>) -> Option<bool> {
    for _ in 0..MAX_OVERFLOW_DRAIN {
        if receive()?.is_none() {
            return Some(false);
        }
    }
    Some(true)
}

fn drain_bounded(
    receive: &mut impl FnMut() -> Option<Option<Vec<u8>>>,
    mut handle: impl FnMut(&[u8]) -> Option<()>,
) -> Option<bool> {
    for n in 0..=MAX_NORMAL_MESSAGES {
        let Some(bytes) = receive()? else {
            return Some(false);
        };
        if n == MAX_NORMAL_MESSAGES {
            // Drain the rest of the stale backlog without capnp parsing so the
            // next frame starts clean instead of looping on reset().
            let _ = drain_discard(receive)?;
            return Some(true);
        }
        handle(&bytes)?;
    }
    unreachable!()
}

pub struct Microphone {
    mic: Subscriber,
    alerts: Subscriber,
    audio: Audio,
}

impl Microphone {
    pub fn open() -> Option<Self> {
        if std::env::var("CARROT_PARALLAX_AUDIO").is_ok_and(|value| value != "1") {
            return None;
        }
        let subscribe = |name| {
            let service = openpilot_messaging::services::lookup(name)?;
            Subscriber::for_runtime(name, false, service.queue_size).ok()
        };
        Some(Self {
            mic: subscribe("rawAudioData")?,
            alerts: subscribe("selfdriveState")?,
            audio: Audio::default(),
        })
    }

    // No conflation. Cap per-frame parsing so a stalled producer cannot starve
    // the camera loop, and drain any overflow backlog so the next frame recovers
    // instead of looping on reset().
    fn drain(&mut self, active: bool) -> Option<()> {
        let mut overflow = false;
        for (is_mic, socket) in [(false, &mut self.alerts), (true, &mut self.mic)] {
            let mut read = || socket.receive(Duration::ZERO).ok();
            let socket_overflow = if overflow || (is_mic && !active) {
                drain_discard(&mut read)?
            } else {
                drain_bounded(&mut read, |bytes| {
                    let message = capnp::serialize::read_message_from_flat_slice(
                        &mut &bytes[..],
                        Default::default(),
                    )
                    .ok()?;
                    let root = message.get_root::<event::Reader>().ok()?;
                    let time = root.get_log_mono_time();
                    match root.which().ok()? {
                        event::SelfdriveState(state) if !is_mic => {
                            let sound = state.ok()?.get_alert_sound().ok()?;
                            self.audio.alert(time, u16::from(sound));
                        }
                        event::RawAudioData(raw) if is_mic => {
                            let raw = raw.ok()?;
                            let data = raw.get_data().ok()?;
                            if !root.get_valid()
                                || raw.get_sample_rate() != 16000
                                || data.is_empty()
                                || data.len() % 2 != 0
                                || data.len() > 2 * NEED
                            {
                                return None;
                            }
                            self.audio.push(time, data);
                        }
                        _ => return None,
                    }
                    Some(())
                })?
            };
            overflow |= socket_overflow;
        }
        (!overflow).then_some(())
    }

    pub fn update(&mut self, sample: Option<&mut [f32]>) {
        if self.drain(sample.is_some()).is_none() {
            self.audio.reset();
            return;
        }
        if let (Some(sample), Ok(now)) = (sample, crate::clock::timestamp()) {
            self.audio.fill(now, sample);
        } else {
            self.audio.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_audio_fixture_and_alert_mask() {
        let mut audio = Audio::default();
        let mut sample = vec![0.; 8475];
        for i in 0..33 {
            let bytes: Vec<_> = (i * 800..i * 800 + 800)
                .flat_map(|n| ((n * 83 % 65000 - 32500) as i16).to_le_bytes())
                .collect();
            audio.push((i as u64 + 1) * 50000000, &bytes);
        }
        audio.fill(1650000000, &mut sample);
        for (k, v) in [
            (0, 5.996881),
            (1, 3.0537596),
            (34, -6.297361),
            (64, 8.727404),
            (91, 3.4442647),
            (15 * 128 + 42, -8.409916),
            (15 * 128 + 72, 5.4824004),
        ] {
            assert!((sample[6411 + k] - v).abs() < 1e-5);
        }
        audio.alert(600000000, 4);
        audio.alert(750000000, 0);
        sample.fill(0.);
        audio.fill(1650000000, &mut sample);
        assert_eq!(&sample[8459..8463], &[1.; 4]);
        assert!(sample[8463..].iter().all(|&v| v == 0.));
        assert!(sample[6411 + 4 * 128..8459].iter().all(|&v| v == 0.));
        sample.fill(0.);
        audio.fill(1900000000, &mut sample);
        assert!(sample.iter().all(|&v| v == 0.));
        audio.push(1950000000, &[0; 1600]);
        audio.fill(1950000000, &mut sample);
        assert!(sample.iter().all(|&v| v == 0.));
    }

    #[test]
    fn warmup_and_partial_hops_match_uncached_frames() {
        let mut audio = Audio::default();
        let mut sample = vec![0.; 8475];
        for i in 1..=38u64 {
            let n = if i == 34 { 803 } else { 800 };
            let bytes: Vec<_> = (0..n)
                .flat_map(|j| ((i * 193 + j * 13) as i16).to_le_bytes())
                .collect();
            audio.push(i * 50000000, &bytes);
            if i == 36 {
                continue;
            }
            sample.fill(0.);
            audio.fill(i * 50000000, &mut sample);
            if i < 33 {
                assert!(sample.iter().all(|v| *v == 0.));
                assert_eq!(audio.features.len(), 1 + (audio.pcm.len() - WIN) / HOP);
            } else {
                let mut fresh = Audio::default();
                fresh.push(
                    audio.last,
                    &audio
                        .pcm
                        .iter()
                        .flat_map(|v| v.to_le_bytes())
                        .collect::<Vec<_>>(),
                );
                let mut expected = vec![0.; 8475];
                fresh.fill(audio.last, &mut expected);
                assert_eq!(sample, expected);
            }
        }
    }

    #[test]
    fn overflow_drains_backlog_and_next_frame_recovers() {
        let mut queue: VecDeque<Vec<u8>> = (0..80).map(|i| vec![i as u8]).collect();
        let mut parsed = 0usize;
        let overflow = drain_bounded(&mut || Some(queue.pop_front()), |_| {
            parsed += 1;
            Some(())
        });
        assert_eq!(overflow, Some(true));
        assert_eq!(parsed, MAX_NORMAL_MESSAGES);
        assert!(queue.is_empty(), "backlog must be drained on overflow");

        // Next frame receives a fresh message cleanly without overflowing.
        queue.push_back(vec![99]);
        let mut recovered = Vec::new();
        let next = drain_bounded(&mut || Some(queue.pop_front()), |bytes| {
            recovered.push(bytes[0]);
            Some(())
        });
        assert_eq!(next, Some(false));
        assert_eq!(recovered, vec![99]);

        // Runaway backlog exceeding MAX_OVERFLOW_DRAIN stays bounded.
        let mut huge: VecDeque<Vec<u8>> = (0..(MAX_NORMAL_MESSAGES + MAX_OVERFLOW_DRAIN + 25))
            .map(|_| vec![0])
            .collect();
        let capped = drain_bounded(&mut || Some(huge.pop_front()), |_| Some(()));
        assert_eq!(capped, Some(true));
        assert_eq!(huge.len(), 24);
    }
}
