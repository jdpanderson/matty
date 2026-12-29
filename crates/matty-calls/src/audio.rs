//! The microphone and the speakers, and what happens to the sound between
//! them and the network.
//!
//! One thread does all the work in steps of 10 ms. The devices' callbacks
//! only copy samples into or out of a ring buffer and wake it: they run on a
//! thread that must never wait.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use sonora::config::{
    AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression,
};
use sonora::{AudioProcessing, StreamConfig};
use tokio::sync::mpsc::UnboundedSender;

use crate::voices::Voices;
use crate::{FRAME, PACKET, RATE};

/// Bits per second of the user's voice: Opus is clear for speech from 24.
const BITRATE: u32 = 32_000;
/// The longest Opus packet asked for.
const MAX_PACKET: usize = 1_000;

/// Where a call's sound comes from and goes to.
pub enum Sound {
    /// The system's microphone and speakers.
    Devices,
    /// Functions, for tests and for people simulated in them.
    Virtual(VirtualSound),
}

type Fill = Box<dyn FnMut(&mut [f32]) + Send>;
type Take = Box<dyn FnMut(&[f32]) + Send>;

/// A microphone and speakers made of functions, each called every 10 ms with
/// 480 samples of one channel at 48 kHz.
pub struct VirtualSound {
    /// Fills in what the microphone picks up.
    pub microphone: Fill,
    /// Takes what the speakers play.
    pub speakers: Take,
}

/// 20 ms of the user's voice, encoded.
pub(crate) struct Packet {
    pub(crate) opus: Vec<u8>,
    /// How loud it is, in decibels below the loudest: -127 to 0.
    pub(crate) level: i8,
}

/// What the sound thread tells the call.
pub(crate) enum FromAudio {
    Packet(Packet),
    /// The microphone opened, or why it could not.
    Microphone(Result<(), String>),
    /// The speakers could not be opened.
    NoSpeakers(String),
}

/// The running sound thread. Dropping it closes the devices.
pub(crate) struct Audio {
    commands: Sender<bool>,
    thread: thread::Thread,
}

impl Audio {
    /// Opens the speakers and plays `voices`. The microphone stays closed
    /// until [`Audio::talk`].
    pub(crate) fn start(
        sound: Sound,
        voices: Arc<Mutex<Voices>>,
        out: UnboundedSender<FromAudio>,
    ) -> std::io::Result<Self> {
        let (commands, receiver) = channel();
        let thread = thread::Builder::new()
            .name("matty-call-sound".into())
            .spawn(move || {
                let engine = Engine::new(voices, out);
                match sound {
                    Sound::Devices => engine.run_devices(&receiver),
                    Sound::Virtual(sound) => engine.run_virtual(sound, &receiver),
                }
            })?;
        Ok(Self {
            commands,
            thread: thread.thread().clone(),
        })
    }

    /// Opens or closes the microphone. Closed, the system shows it unused.
    pub(crate) fn talk(&self, on: bool) {
        let _ = self.commands.send(on);
        self.thread.unpark();
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        // The thread sees the channel closed once this returns.
        let (closed, _) = channel();
        self.commands = closed;
        self.thread.unpark();
    }
}

struct Engine {
    voices: Arc<Mutex<Voices>>,
    out: UnboundedSender<FromAudio>,
    processing: AudioProcessing,
    encoder: Option<ropus::Encoder>,
    /// Cleaned samples waiting to fill a packet.
    pending: Vec<f32>,
}

impl Engine {
    fn new(voices: Arc<Mutex<Voices>>, out: UnboundedSender<FromAudio>) -> Self {
        let config = sonora::Config {
            high_pass_filter: Some(HighPassFilter::default()),
            echo_canceller: Some(EchoCanceller::default()),
            noise_suppression: Some(NoiseSuppression::default()),
            gain_controller2: Some(GainController2 {
                adaptive_digital: Some(AdaptiveDigital::default()),
                ..GainController2::default()
            }),
            ..sonora::Config::default()
        };
        let stream = StreamConfig::new(RATE, 1);
        Self {
            voices,
            out,
            processing: AudioProcessing::builder()
                .config(config)
                .capture_config(stream)
                .render_config(stream)
                .build(),
            encoder: encoder(),
            pending: Vec::with_capacity(PACKET),
        }
    }

    /// The next 10 ms for speakers running at `rate`, which the echo
    /// canceller remembers.
    fn play(&mut self, rate: u32, speakers: &mut Vec<f32>) {
        let mut mixed = [0.0; FRAME];
        self.voices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .mix(&mut mixed, Instant::now());
        speakers.resize(rate as usize / 100, 0.0);
        let to = StreamConfig::new(rate, 1);
        let from = StreamConfig::new(RATE, 1);
        if let Err(error) = self.processing.process_render_f32_with_config(
            &[&mixed],
            &from,
            &to,
            &mut [speakers.as_mut_slice()],
        ) {
            tracing::debug!(?error, "the speakers' sound was not processed");
        }
    }

    /// Takes 10 ms from a microphone running at `rate`.
    fn hear(&mut self, rate: u32, microphone: &[f32]) {
        let mut clean = [0.0; FRAME];
        if let Err(error) = self.processing.process_capture_f32_with_config(
            &[microphone],
            &StreamConfig::new(rate, 1),
            &StreamConfig::new(RATE, 1),
            &mut [&mut clean],
        ) {
            tracing::debug!(?error, "the microphone's sound was not processed");
            return;
        }
        self.pending.extend(clean);
        if self.pending.len() < PACKET {
            return;
        }
        let level = level(&self.pending);
        let mut opus = vec![0; MAX_PACKET];
        let encoded = self
            .encoder
            .as_mut()
            .map(|encoder| encoder.encode_float(&self.pending, &mut opus));
        self.pending.clear();
        match encoded {
            Some(Ok(length)) => {
                opus.truncate(length);
                let _ = self.out.send(FromAudio::Packet(Packet { opus, level }));
            }
            Some(Err(error)) => tracing::warn!(?error, "could not encode the microphone's sound"),
            None => {}
        }
    }

    fn run_virtual(mut self, mut sound: VirtualSound, commands: &Receiver<bool>) {
        let step = Duration::from_millis(10);
        let mut next = Instant::now();
        let mut talking = false;
        let mut buffer = Vec::new();
        loop {
            match commands.try_recv() {
                Ok(on) => {
                    talking = on;
                    let _ = self.out.send(FromAudio::Microphone(Ok(())));
                }
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
            self.play(RATE, &mut buffer);
            (sound.speakers)(&buffer);
            if talking {
                buffer.fill(0.0);
                (sound.microphone)(&mut buffer);
                self.hear(RATE, &buffer);
            }
            next += step;
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    }

    fn run_devices(mut self, commands: &Receiver<bool>) {
        let host = cpal::default_host();
        let mut speakers = match Speakers::open(&host) {
            Ok(speakers) => Some(speakers),
            Err(error) => {
                let _ = self.out.send(FromAudio::NoSpeakers(error.to_string()));
                None
            }
        };
        let mut microphone: Option<Microphone> = None;
        let mut buffer = Vec::new();
        loop {
            match commands.try_recv() {
                Ok(true) if microphone.is_none() => {
                    let opened = Microphone::open(&host).map(|opened| microphone = Some(opened));
                    let _ = self.out.send(FromAudio::Microphone(
                        opened.map_err(|error| error.to_string()),
                    ));
                }
                Ok(true) => {}
                Ok(false) => {
                    microphone = None;
                    self.pending.clear();
                }
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
            if let Some(speakers) = &mut speakers {
                while speakers.wants_more() {
                    self.play(speakers.rate, &mut buffer);
                    let _ = speakers.ring.push_partial_slice(&buffer);
                }
            }
            if let Some(microphone) = &mut microphone {
                buffer.resize(microphone.rate as usize / 100, 0.0);
                while microphone.ring.pop_entire_slice(&mut buffer).is_ok() {
                    self.hear(microphone.rate, &buffer);
                }
            }
            // The devices wake it when there is work; the wait only bounds
            // how long a lost wake lasts.
            thread::park_timeout(Duration::from_millis(50));
        }
    }
}

/// The encoder for the user's voice, or nothing to send if it refuses.
fn encoder() -> Option<ropus::Encoder> {
    ropus::Encoder::builder(RATE, ropus::Channels::Mono, ropus::Application::Voip)
        .bitrate(ropus::Bitrate::try_bits(BITRATE).ok()?)
        .inband_fec(ropus::InbandFec::Enabled)
        .packet_loss_perc(5)
        .build()
        .map_err(|error| tracing::error!(?error, "no Opus encoder"))
        .ok()
}

/// The loudness of `samples` as RFC 6464 has it: -127 (silence) to 0.
fn level(samples: &[f32]) -> i8 {
    let power = samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32;
    (10.0 * power.max(1e-13).log10()).clamp(-127.0, 0.0) as i8
}

struct Speakers {
    ring: Producer<f32>,
    rate: u32,
    /// The most samples the device has asked for at once.
    asks: Arc<AtomicUsize>,
    _stream: cpal::Stream,
}

impl Speakers {
    fn open(host: &cpal::Host) -> Result<Self, cpal::Error> {
        let device = host
            .default_output_device()
            .ok_or(cpal::ErrorKind::DeviceNotAvailable)?;
        let config = device.default_output_config()?;
        let rate = config.sample_rate();
        let (ring, samples) = RingBuffer::new(rate as usize);
        let asks = Arc::new(AtomicUsize::new(0));
        let play = Play {
            samples,
            asks: asks.clone(),
            worker: thread::current(),
            channels: usize::from(config.channels()).max(1),
        };
        let stream = match config.sample_format() {
            SampleFormat::F32 => play.stream::<f32>(&device, config.config()),
            SampleFormat::I16 => play.stream::<i16>(&device, config.config()),
            SampleFormat::I32 => play.stream::<i32>(&device, config.config()),
            SampleFormat::U8 => play.stream::<u8>(&device, config.config()),
            _ => Err(cpal::ErrorKind::UnsupportedConfig.into()),
        }?;
        stream.play()?;
        Ok(Self {
            ring,
            rate,
            asks,
            _stream: stream,
        })
    }

    /// Whether the device could ask for more than is ready: what it takes
    /// at once and 10 ms on top, for the time the sound thread needs.
    fn wants_more(&self) -> bool {
        let ready = self.ring.buffer().capacity() - self.ring.slots();
        let step = self.rate as usize / 100;
        let wanted = (self.asks.load(Ordering::Relaxed) + step)
            .min(self.ring.buffer().capacity().saturating_sub(step));
        ready < wanted
    }
}

/// What the speakers' callback holds.
struct Play {
    samples: Consumer<f32>,
    asks: Arc<AtomicUsize>,
    worker: thread::Thread,
    channels: usize,
}

impl Play {
    fn stream<T: SizedSample + FromSample<f32>>(
        mut self,
        device: &cpal::Device,
        config: cpal::StreamConfig,
    ) -> Result<cpal::Stream, cpal::Error> {
        device.build_output_stream(
            config,
            move |out: &mut [T], _| {
                self.asks
                    .fetch_max(out.len() / self.channels, Ordering::Relaxed);
                for frame in out.chunks_mut(self.channels) {
                    frame.fill(T::from_sample(self.samples.pop().unwrap_or(0.0)));
                }
                self.worker.unpark();
            },
            |error| tracing::warn!(%error, "the speakers stopped"),
            None,
        )
    }
}

struct Microphone {
    ring: Consumer<f32>,
    rate: u32,
    _stream: cpal::Stream,
}

impl Microphone {
    fn open(host: &cpal::Host) -> Result<Self, cpal::Error> {
        let device = host
            .default_input_device()
            .ok_or(cpal::ErrorKind::DeviceNotAvailable)?;
        let config = device.default_input_config()?;
        let rate = config.sample_rate();
        let (samples, ring) = RingBuffer::new(rate as usize);
        let record = Record {
            samples,
            worker: thread::current(),
            channels: usize::from(config.channels()).max(1),
        };
        let stream = match config.sample_format() {
            SampleFormat::F32 => record.stream::<f32>(&device, config.config()),
            SampleFormat::I16 => record.stream::<i16>(&device, config.config()),
            SampleFormat::I32 => record.stream::<i32>(&device, config.config()),
            SampleFormat::U8 => record.stream::<u8>(&device, config.config()),
            _ => Err(cpal::ErrorKind::UnsupportedConfig.into()),
        }?;
        stream.play()?;
        Ok(Self {
            ring,
            rate,
            _stream: stream,
        })
    }
}

/// What the microphone's callback holds.
struct Record {
    samples: Producer<f32>,
    worker: thread::Thread,
    channels: usize,
}

impl Record {
    fn stream<T: SizedSample>(
        mut self,
        device: &cpal::Device,
        config: cpal::StreamConfig,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        f32: FromSample<T>,
    {
        device.build_input_stream(
            config,
            move |heard: &[T], _| {
                for frame in heard.chunks(self.channels) {
                    let sum: f32 = frame.iter().map(|sample| f32::from_sample(*sample)).sum();
                    // Full only when the sound thread is a second behind.
                    let _ = self.samples.push(sum / frame.len() as f32);
                }
                self.worker.unpark();
            },
            |error| tracing::warn!(%error, "the microphone stopped"),
            None,
        )
    }
}
