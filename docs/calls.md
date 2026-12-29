# Voice calls

**A prototype** (#2076), on the desktop app only. It joins and starts the calls
of Mattermost's own Calls plugin, so the others can be in Mattermost's web,
desktop or phone app.

What works: start a call from the phone button in a channel's header, join one
that is going on from there or from its message, hear and be heard, see who is
in it, who is muted and who is talking, mute, leave, and look at other channels
or servers meanwhile. A dropped connection to the server is picked up again
within 30 seconds without the sound stopping.

## What the server needs

- The Calls plugin, version 1, which comes with every Mattermost release up to
  12.2. Version 2 moves the media to a separate LiveKit server and speaks
  another protocol. No release comes with it yet, and Matty does not support
  it. `matty-calls` is where a second transport would go; the app and the
  model would not change.
- Calls turned on for everyone. In the plugin's test mode only system admins
  can start one, and the button stays away.
- A license for calls in channels. Without one Mattermost allows them in
  direct messages only.
- UDP from the computer to the server's port 8443, as for Mattermost's apps.

## How it is built

| Part | What it does |
| --- | --- |
| `matty-api` `endpoints/calls.rs`, `ws` | the plugin's REST API; requests on a WebSocket that get no reply, and binary ones |
| `matty-model` `calls.rs` | which calls are going on and who is in them, from REST and the plugin's events; where the user may start one |
| `matty-sync` | asks at every connection, follows the events, sends `ChangeSet::Calls` |
| `matty-calls` | the call itself, on two threads of its own: signaling, WebRTC, sound |
| `matty-app` `calls.rs`, `main_window/calls.rs` | the header's button, the message, the bar |

`matty-calls` holds no GPUI and is built for macOS, Windows and Linux. The web
app and the phone app do not have it.

The media is all Rust, with no C++ library: [str0m] carries WebRTC, [ropus]
encodes and decodes Opus, [neteq] evens out late and lost packets, [sonora]
takes out echo and noise (the last two are ports of WebRTC's own code), and
[cpal] reaches the devices. LiveKit's build of Google's WebRTC library, which
Zed uses, did the same job in 20 MB, downloads 86 MB at build time and needs
clang 21 on Linux. Its library also has FFmpeg (LGPL-2.1) linked in, whose
terms Matty would have to meet (#2076 has the details, and a design and a
spike by francislavoie that this prototype can be compared with).

The microphone is open only while the user is not muted, so the system's
"microphone in use" light tells the truth.

## Trying it

    MATTY_MM_VERSION=12.0 scripts/dev-server up
    scripts/seed.py

Turn off the plugin's test mode in the System Console (Plugins, Calls). Then
let someone simulated join: they play a note, and print how loud the others
are and which notes they hear.

    cargo run -p matty-calls --example caller -- \
        http://localhost:8065 ada.lovelace 'Password1!' <channel id> 60 400

`devices` instead of the note uses the real microphone and speakers.

On Linux the build needs ALSA's development files (`libasound2-dev`), and the
app needs `libasound.so.2`, which desktops have.

## What is missing before it can ship

- **Networks that block UDP.** The plugin also takes TCP on the same port and
  can hand out TURN servers. Matty tries neither yet, so a call from such a
  network ends with "The call was lost".
- **Ringing.** A direct message call shows as a message with a Join button;
  nothing rings.
- **Choosing devices.** It uses the system's defaults, and does not follow a
  change of default (headphones plugged in) until the next call.
- Seeing shared screens, video, raised hands, reactions, host controls,
  recordings and captions.
- Calls version 2.
- Tried by ear on real machines: echo with open speakers, Bluetooth headsets,
  and a long call. So far it has met simulated devices only.
- The release workflow needs `scripts/ci/alsa-dev` in its Linux jobs, and
  `.github/workflows/calls.yml` goes away.

[str0m]: https://crates.io/crates/str0m
[ropus]: https://crates.io/crates/ropus
[neteq]: https://crates.io/crates/neteq
[sonora]: https://crates.io/crates/sonora
[cpal]: https://crates.io/crates/cpal
