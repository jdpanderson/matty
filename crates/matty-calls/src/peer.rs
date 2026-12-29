//! The WebRTC connection to the server: one microphone track up, one track
//! per other person down, all Opus.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use neteq::RtpHeader;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::media::{Direction, MediaKind, Mid};
use str0m::net::{Receive, Transmit};
use str0m::rtp::{ExtensionValues, RtpWrite, SeqNo};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig, RtcError};

use crate::audio::Packet;
use crate::voices::Voices;
use crate::{PACKET, RATE};

/// What the connection wants done.
pub(crate) enum Step {
    /// Send this over the network.
    Send(Transmit),
    /// Sound can go both ways.
    Connected,
    /// The connection is lost for good.
    Lost,
    /// Nothing until then.
    Wait(Instant),
}

pub(crate) struct Peer {
    rtc: Rtc,
    pending: Option<SdpPendingOffer>,
    /// The microphone's track.
    mid: Mid,
    voices: Arc<Mutex<Voices>>,
    connected: bool,
    seq: u64,
    time: u32,
    spoke: Option<Instant>,
}

impl Peer {
    /// A connection and the offer that opens it. The microphone's track is
    /// in the first offer: the server only knows of it once it carries
    /// sound, and Matty then never has to offer again, which could cross
    /// with an offer from the server.
    pub(crate) fn new(
        voices: Arc<Mutex<Voices>>,
        now: Instant,
    ) -> Result<(Self, String), RtcError> {
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .enable_opus(true, false)
            .set_rtp_mode(true)
            .build(now);
        let mut changes = rtc.sdp_api();
        // The server treats a client as ready once this channel is open.
        changes.add_channel("calls-dc".into());
        let mid = changes.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let (offer, pending) = changes
            .apply()
            .ok_or(RtcError::RemoteSdp("nothing to offer".into()))?;
        let peer = Self {
            rtc,
            pending: Some(pending),
            mid,
            voices,
            connected: false,
            seq: 0,
            time: 0,
            spoke: None,
        };
        Ok((peer, offer.to_sdp_string()))
    }

    /// Takes the server's answer to the first offer.
    pub(crate) fn answered(&mut self, sdp: &str) -> Result<(), RtcError> {
        let answer = SdpAnswer::from_sdp_string(sdp)?;
        match self.pending.take() {
            Some(pending) => self.rtc.sdp_api().accept_answer(pending, answer),
            None => Ok(()),
        }
    }

    /// Answers an offer from the server, which makes one whenever a voice
    /// comes or goes.
    pub(crate) fn offered(&mut self, sdp: &str) -> Result<String, RtcError> {
        let offer = SdpOffer::from_sdp_string(sdp)?;
        Ok(self.rtc.sdp_api().accept_offer(offer)?.to_sdp_string())
    }

    pub(crate) fn add_local(&mut self, candidate: Candidate) -> bool {
        self.rtc.add_local_candidate(candidate).is_some()
    }

    pub(crate) fn add_remote(&mut self, candidate: Candidate) {
        self.rtc.add_remote_candidate(candidate);
    }

    /// Takes a packet from the network.
    pub(crate) fn receive(&mut self, now: Instant, packet: Receive) -> Result<(), RtcError> {
        self.rtc.handle_input(Input::Receive(now, packet))
    }

    /// Sends 20 ms of the user's voice.
    pub(crate) fn speak(&mut self, packet: Packet, now: Instant) {
        if !self.connected {
            return;
        }
        let Some(pt) = self
            .rtc
            .codec_config()
            .params()
            .first()
            .map(|params| params.pt())
        else {
            return;
        };
        // While muted nothing was sent, but time went on for the listeners.
        let quiet = self
            .spoke
            .map_or(Duration::ZERO, |spoke| now.saturating_duration_since(spoke));
        let resumes = self.spoke.is_none() || quiet > Duration::from_millis(200);
        let step = if resumes {
            (quiet.as_millis() as u32).wrapping_mul(RATE / 1_000)
        } else {
            PACKET as u32
        };
        self.time = self.time.wrapping_add(step);
        self.seq += 1;
        self.spoke = Some(now);
        let mut direct = self.rtc.direct_api();
        let Some(stream) = direct.stream_tx_by_mid(self.mid, None) else {
            return;
        };
        let extensions = ExtensionValues {
            audio_level: Some(packet.level),
            voice_activity: Some(packet.level > -60),
            ..ExtensionValues::default()
        };
        stream.write_rtp(
            RtpWrite::new(pt, SeqNo::from(self.seq), self.time, now, packet.opus)
                .marker(resumes)
                .ext_vals(extensions),
        );
    }

    /// What to do next. Ask until it says [`Step::Wait`].
    pub(crate) fn step(&mut self) -> Result<Step, RtcError> {
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(at) => return Ok(Step::Wait(at)),
                Output::Transmit(transmit) => return Ok(Step::Send(transmit)),
                Output::Event(Event::RtpPacket(packet)) => {
                    let header = RtpHeader {
                        marker_bit: packet.header.marker,
                        payload_type: *packet.header.payload_type,
                        sequence_number: packet.header.sequence_number,
                        timestamp: packet.header.timestamp,
                        ssrc: *packet.header.ssrc,
                    };
                    self.voices
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(header, &packet.payload, packet.timestamp);
                }
                Output::Event(Event::Connected) => {
                    self.connected = true;
                    return Ok(Step::Connected);
                }
                Output::Event(Event::IceConnectionStateChange(
                    IceConnectionState::Disconnected,
                )) => return Ok(Step::Lost),
                Output::Event(event) => tracing::debug!(?event, "call connection"),
            }
        }
    }

    /// Lets time pass up to `now`.
    pub(crate) fn wake(&mut self, now: Instant) -> Result<(), RtcError> {
        self.rtc.handle_input(Input::Timeout(now))
    }
}
