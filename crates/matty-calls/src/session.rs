//! One call from joining to leaving: Mattermost's Calls messages on one
//! side, [`Peer`] and the sound on the other.

use std::collections::HashMap;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use matty_api::Client;
use matty_api::ws::{RawEvent, Resume, WsConfig, WsConnection, WsMessage};
use serde::Deserialize;
use serde_json::{Value, json};
use str0m::Candidate;
use str0m::net::{Protocol, Receive};
use tokio::net::UdpSocket;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::audio::{Audio, FromAudio, Sound};
use crate::peer::{Peer, Step};
use crate::voices::Voices;

/// What every message to and from the Calls plugin starts with.
const PREFIX: &str = "custom_com.mattermost.calls_";
/// How long the server has to let the user in and connect the sound.
const CONNECT: Duration = Duration::from_secs(15);
/// How long the server keeps a call open for a lost WebSocket.
const RECONNECT: Duration = Duration::from_secs(30);

/// What happens in the user's own call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallEvent {
    /// Sound goes both ways.
    Connected,
    /// The connection to the server is being picked up again. The sound may
    /// go on.
    Reconnecting,
    /// The connection to the server is back.
    Reconnected,
    /// The microphone could not be opened, with the system's reason. The
    /// user is muted.
    NoMicrophone(String),
    /// Nothing to play sound on, with the system's reason.
    NoSpeakers(String),
    /// The host muted the user.
    Muted,
    /// The call is over for the user. Nothing follows.
    Ended(Ended),
}

/// Why a call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The user left.
    Left,
    /// The call ended for everyone, or the host removed the user.
    Closed,
    /// The server refused, in its own words.
    Refused(String),
    /// The connection could not be made or was lost.
    Lost(String),
}

enum Command {
    Mute(bool),
}

/// The call the user is in. Dropping it leaves.
pub struct Call {
    commands: UnboundedSender<Command>,
}

impl Call {
    /// Mutes or unmutes the user. A call starts muted.
    pub fn set_muted(&self, muted: bool) {
        let _ = self.commands.send(Command::Mute(muted));
    }
}

/// Joins the call in `channel_id`, starting it if there is none.
pub fn join(
    client: Client,
    channel_id: String,
    sound: Sound,
) -> std::io::Result<(Call, async_channel::Receiver<CallEvent>)> {
    let (commands, command_rx) = unbounded_channel();
    let (events, event_rx) = async_channel::unbounded();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    std::thread::Builder::new()
        .name("matty-call".into())
        .spawn(move || {
            let ended = runtime.block_on(run(&client, &channel_id, sound, command_rx, &events));
            tracing::info!(?ended, "the call ended");
            let _ = events.try_send(CallEvent::Ended(ended));
        })?;
    Ok((Call { commands }, event_rx))
}

/// The Calls plugin's half of the protocol.
struct Signaling<'a> {
    client: &'a Client,
    channel_id: &'a str,
    socket: WsConnection,
    messages: UnboundedReceiver<WsMessage>,
    /// The connection the user joined on, which names them in the call.
    original: String,
    current: String,
    next_seq: i64,
}

impl<'a> Signaling<'a> {
    async fn open(client: &'a Client, channel_id: &'a str) -> Result<Signaling<'a>, Ended> {
        let (socket, messages) = WsConnection::resume(client, config(), None)
            .await
            .map_err(|error| Ended::Lost(error.to_string()))?;
        let id = socket.hello().connection_id.clone();
        Ok(Self {
            client,
            channel_id,
            socket,
            messages,
            original: id.clone(),
            current: id,
            next_seq: 1,
        })
    }

    fn send(&self, name: &str, data: Value) {
        self.socket.post(&format!("{PREFIX}{name}"), data);
    }

    /// Sends an SDP, compressed because the server takes at most 8 KiB.
    fn send_sdp(&self, kind: &str, sdp: &str) {
        let text = json!({ "type": kind, "sdp": sdp }).to_string();
        let mut packed = ZlibEncoder::new(Vec::new(), Compression::default());
        let packed = packed
            .write_all(text.as_bytes())
            .and_then(|()| packed.finish());
        if let Ok(packed) = packed {
            self.socket.post_bytes(&format!("{PREFIX}sdp"), packed);
        }
    }

    /// Picks up a lost WebSocket. The server keeps the user in the call for
    /// [`RECONNECT`].
    async fn reopen(&mut self) -> Result<(), Ended> {
        let until = Instant::now() + RECONNECT;
        let mut wait = Duration::from_secs(1);
        loop {
            let resume = Resume {
                connection_id: self.current.clone(),
                sequence_number: self.next_seq,
            };
            match WsConnection::resume(self.client, config(), Some(&resume)).await {
                Ok((socket, messages)) => {
                    self.socket = socket;
                    self.messages = messages;
                    self.rejoin(&self.current);
                    return Ok(());
                }
                Err(error) if Instant::now() + wait > until => {
                    return Err(Ended::Lost(error.to_string()));
                }
                Err(_) => tokio::time::sleep(wait).await,
            }
            wait += Duration::from_millis(500);
        }
    }

    /// Tells the plugin which call this connection belongs to.
    fn rejoin(&self, previous: &str) {
        self.send(
            "reconnect",
            json!({
                "channelID": self.channel_id,
                "originalConnID": self.original,
                "prevConnID": previous,
            }),
        );
    }
}

fn config() -> WsConfig {
    WsConfig {
        ping_interval: Duration::from_secs(5),
        pong_timeout: Duration::from_secs(5),
    }
}

/// What the server says about the connection, as JSON inside a `signal`.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Signal {
    Answer { sdp: String },
    Offer { sdp: String },
    Candidate { candidate: RemoteCandidate },
}

#[derive(Deserialize)]
struct RemoteCandidate {
    candidate: String,
}

/// A packet from the network: the bytes, who sent it, and where it arrived.
type Arrived = (Vec<u8>, SocketAddr, SocketAddr);

/// The UDP sockets the call uses, one for each of this computer's addresses
/// the server can be reached from.
struct Sockets {
    open: HashMap<SocketAddr, Arc<UdpSocket>>,
    arrived: UnboundedSender<Arrived>,
}

impl Sockets {
    /// Opens a socket on the address the system would reach `remote` from,
    /// unless there is one. `None` when there is or it cannot be reached.
    fn toward(&mut self, remote: SocketAddr) -> Option<SocketAddr> {
        let any: IpAddr = match remote {
            SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
            SocketAddr::V6(_) => std::net::Ipv6Addr::UNSPECIFIED.into(),
        };
        // Connecting a UDP socket sends nothing, it only picks the route.
        let probe = StdUdpSocket::bind((any, 0)).ok()?;
        probe.connect(remote).ok()?;
        let ip = probe.local_addr().ok()?.ip();
        if self.open.keys().any(|local| local.ip() == ip) {
            return None;
        }
        let socket = StdUdpSocket::bind((ip, 0)).ok()?;
        socket.set_nonblocking(true).ok()?;
        let socket = Arc::new(UdpSocket::from_std(socket).ok()?);
        let local = socket.local_addr().ok()?;
        self.open.insert(local, socket.clone());
        let arrived = self.arrived.clone();
        tokio::spawn(async move {
            let mut buffer = vec![0; 2_000];
            loop {
                match socket.recv_from(&mut buffer).await {
                    Ok((length, source)) => {
                        let packet = (buffer[..length].to_vec(), source, local);
                        if arrived.send(packet).is_err() {
                            return;
                        }
                    }
                    // Windows reports an unreachable port here; the next
                    // packet may still come.
                    Err(error) => {
                        tracing::debug!(%error, "call socket");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
        });
        Some(local)
    }
}

async fn run(
    client: &Client,
    channel_id: &str,
    sound: Sound,
    mut commands: UnboundedReceiver<Command>,
    events: &async_channel::Sender<CallEvent>,
) -> Ended {
    let mut signaling = match Signaling::open(client, channel_id).await {
        Ok(signaling) => signaling,
        Err(ended) => return ended,
    };
    signaling.send("join", json!({ "channelID": channel_id }));
    let ended = connected(&mut signaling, sound, &mut commands, events).await;
    signaling.send("leave", Value::Null);
    signaling.socket.close();
    // Lets the last frames out before the runtime goes.
    while signaling.messages.recv().await.is_some() {}
    ended
}

async fn connected(
    signaling: &mut Signaling<'_>,
    sound: Sound,
    commands: &mut UnboundedReceiver<Command>,
    events: &async_channel::Sender<CallEvent>,
) -> Ended {
    let tell = |event| drop(events.try_send(event));
    let lost = |error: &dyn std::fmt::Display| Ended::Lost(error.to_string());
    let voices = Arc::new(Mutex::new(Voices::default()));
    let (from_audio, mut heard) = unbounded_channel();
    let audio = match Audio::start(sound, voices.clone(), from_audio) {
        Ok(audio) => audio,
        Err(error) => return lost(&error),
    };
    let (arrived, mut packets) = unbounded_channel();
    let mut sockets = Sockets {
        open: HashMap::new(),
        arrived,
    };
    let mut peer: Option<Peer> = None;
    let mut muted = true;
    let mut deadline = Some(Instant::now() + CONNECT);
    loop {
        // What the connection wants sent, and when it wants to be asked again.
        let mut wake = Instant::now() + Duration::from_secs(1);
        while let Some(peer) = &mut peer {
            match peer.step() {
                Ok(Step::Send(packet)) => {
                    if let Some(socket) = sockets.open.get(&packet.source) {
                        let _ = socket.try_send_to(&packet.contents, packet.destination);
                    }
                }
                Ok(Step::Connected) => {
                    deadline = None;
                    tell(CallEvent::Connected);
                }
                Ok(Step::Lost) => return Ended::Lost("the connection was lost".into()),
                Ok(Step::Wait(at)) => {
                    wake = at;
                    break;
                }
                Err(error) => return lost(&error),
            }
        }
        if deadline.is_some_and(|deadline| Instant::now() > deadline) {
            return Ended::Lost("the server did not answer".into());
        }
        let result = tokio::select! {
            command = commands.recv() => match command {
                Some(Command::Mute(on)) => {
                    muted = on;
                    audio.talk(!on);
                    signaling.send(if on { "mute" } else { "unmute" }, Value::Null);
                    Ok(())
                }
                None => return Ended::Left,
            },
            Some(heard) = heard.recv() => {
                match heard {
                    FromAudio::Packet(packet) => {
                        if let Some(peer) = peer.as_mut().filter(|_| !muted) {
                            peer.speak(packet, Instant::now());
                        }
                    }
                    FromAudio::Microphone(Ok(())) => {}
                    FromAudio::Microphone(Err(error)) => {
                        muted = true;
                        signaling.send("mute", Value::Null);
                        tell(CallEvent::NoMicrophone(error));
                    }
                    FromAudio::NoSpeakers(error) => tell(CallEvent::NoSpeakers(error)),
                }
                Ok(())
            }
            Some((bytes, source, destination)) = packets.recv() => {
                match (&mut peer, bytes.as_slice().try_into()) {
                    (Some(peer), Ok(contents)) => peer.receive(Instant::now(), Receive {
                        proto: Protocol::Udp,
                        source,
                        destination,
                        contents,
                    }),
                    _ => Ok(()),
                }
            }
            () = tokio::time::sleep_until(wake.into()) => Ok(()),
            message = signaling.messages.recv() => match message {
                Some(WsMessage::Event(event)) => {
                    signaling.next_seq = event.seq + 1;
                    let Some(name) = event.event.strip_prefix(PREFIX) else { continue };
                    let mine = event.data["connID"].as_str()
                        .is_some_and(|id| id == signaling.original || id == signaling.current);
                    let here = channel_of(&event) == signaling.channel_id;
                    match name {
                        "join" if mine && peer.is_none() => {
                            match Peer::new(voices.clone(), Instant::now()) {
                                Ok((new, offer)) => {
                                    signaling.send_sdp("offer", &offer);
                                    peer = Some(new);
                                    // Unmuted before the server let the
                                    // user in, which it passed over.
                                    if !muted {
                                        signaling.send("unmute", Value::Null);
                                    }
                                }
                                Err(error) => return lost(&error),
                            }
                            Ok(())
                        }
                        "error" if mine => {
                            return Ended::Refused(
                                event.data["data"].as_str().unwrap_or_default().to_owned(),
                            );
                        }
                        "call_end" if here => return Ended::Closed,
                        "host_removed" if here && names(&event, signaling) => return Ended::Closed,
                        "host_mute" if here && names(&event, signaling) => {
                            muted = true;
                            audio.talk(false);
                            signaling.send("mute", Value::Null);
                            tell(CallEvent::Muted);
                            Ok(())
                        }
                        "signal" if mine => match &mut peer {
                            Some(peer) => signal(&event, peer, &mut sockets, signaling),
                            None => Ok(()),
                        },
                        _ => Ok(()),
                    }
                }
                // The server could not resume: this is a new connection, so
                // the plugin has to be told again.
                Some(WsMessage::Hello(hello)) => {
                    let previous = std::mem::replace(&mut signaling.current, hello.connection_id);
                    signaling.next_seq = 1;
                    signaling.rejoin(&previous);
                    Ok(())
                }
                Some(WsMessage::Disconnected { .. }) | None => {
                    tell(CallEvent::Reconnecting);
                    // The sound waits meanwhile; the server's side stays up.
                    if let Err(ended) = signaling.reopen().await {
                        return ended;
                    }
                    tell(CallEvent::Reconnected);
                    Ok(())
                }
            },
        };
        let woken = result.and_then(|()| match &mut peer {
            Some(peer) => peer.wake(Instant::now()),
            None => Ok(()),
        });
        if let Err(error) = woken {
            return lost(&error);
        }
    }
}

/// The channel an event is about.
fn channel_of(event: &RawEvent) -> &str {
    event.data["channelID"]
        .as_str()
        .unwrap_or(&event.broadcast.channel_id)
}

/// Whether a host's action is on this user's own connection.
fn names(event: &RawEvent, signaling: &Signaling) -> bool {
    event.data["session_id"].as_str() == Some(&signaling.original)
}

fn signal(
    event: &RawEvent,
    peer: &mut Peer,
    sockets: &mut Sockets,
    signaling: &Signaling,
) -> Result<(), str0m::RtcError> {
    let text = event.data["data"].as_str().unwrap_or_default();
    match serde_json::from_str(text) {
        Ok(Signal::Answer { sdp }) => peer.answered(&sdp),
        Ok(Signal::Offer { sdp }) => {
            let answer = peer.offered(&sdp)?;
            signaling.send_sdp("answer", &answer);
            Ok(())
        }
        Ok(Signal::Candidate { candidate }) => {
            let Ok(remote) = Candidate::from_sdp_string(&candidate.candidate) else {
                return Ok(());
            };
            if remote.proto() != Protocol::Udp {
                return Ok(());
            }
            if let Some(local) = sockets.toward(remote.addr())
                && let Ok(local) = Candidate::host(local, "udp")
                && peer.add_local(local.clone())
            {
                let candidate = json!({
                    "candidate": local.to_sdp_string(),
                    "sdpMid": "0",
                    "sdpMLineIndex": 0,
                });
                signaling.send("ice", json!({ "data": candidate.to_string() }));
            }
            peer.add_remote(remote);
            Ok(())
        }
        Err(error) => {
            tracing::debug!(%error, "a call signal Matty does not know");
            Ok(())
        }
    }
}
