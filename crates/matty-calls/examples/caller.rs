//! Someone in a call, for trying calls without a second person:
//!
//! ```sh
//! cargo run -p matty-calls --example caller -- \
//!     http://localhost:8065 ada.lovelace 'Password1!' <channel id> 30 440
//! ```
//!
//! Joins for that many seconds and hums that note, and says each second how
//! loud the call is and which note is the loudest in it. `devices` in place
//! of the note uses the real microphone and speakers.

#![allow(clippy::print_stdout, clippy::unwrap_used)]

use std::f32::consts::TAU;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use matty_api::{Client, Credentials};
use matty_calls::{Sound, VirtualSound};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, user, password, channel, seconds, note] = args.as_slice() else {
        println!("caller <server> <user> <password> <channel id> <seconds> <note in Hz | devices>");
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let client = runtime
        .block_on(Client::new(server).unwrap().login(&Credentials {
            login_id: user.clone(),
            password: password.clone(),
            mfa_token: None,
            device_id: String::new(),
            ldap_only: false,
        }))
        .unwrap()
        .client;

    let heard = Arc::new(Mutex::new(Vec::<f32>::new()));
    let sound = match note.parse::<f32>() {
        Ok(note) => {
            let mut at = 0u32;
            let heard = heard.clone();
            Sound::Virtual(VirtualSound {
                microphone: Box::new(move |out| {
                    for sample in out {
                        at = (at + 1) % 48_000;
                        // Swells like speech, or the noise suppression
                        // takes the hum for noise.
                        let swell = (TAU * 3.0 * at as f32 / 48_000.0).sin().max(0.0);
                        *sample = 0.3 * swell * (TAU * note * at as f32 / 48_000.0).sin();
                    }
                }),
                speakers: Box::new(move |played| heard.lock().unwrap().extend(played)),
            })
        }
        Err(_) => Sound::Devices,
    };
    let start = Instant::now();
    let (call, events) = matty_calls::join(client, channel.clone(), sound).unwrap();
    call.set_muted(false);
    let mut call = Some(call);
    let until = Duration::from_secs(seconds.parse().unwrap());
    loop {
        std::thread::sleep(Duration::from_millis(if call.is_some() {
            1_000
        } else {
            20
        }));
        while let Ok(event) = events.try_recv() {
            println!("{user} {:>6} ms {event:?}", start.elapsed().as_millis());
            if matches!(event, matty_calls::CallEvent::Ended(_)) {
                return;
            }
        }
        let played = std::mem::take(&mut *heard.lock().unwrap());
        if call.is_some() && !played.is_empty() {
            let power = played.iter().map(|s| s * s).sum::<f32>() / played.len() as f32;
            println!(
                "{user} hears {:.0} dB, {}",
                10.0 * power.max(1e-12).log10(),
                loudest(&played)
            );
        }
        if start.elapsed() > until {
            call = None;
        }
    }
}

/// The loudest whole hundreds of Hz, with the share of the sound they have.
fn loudest(samples: &[f32]) -> String {
    let total: f32 = samples.iter().map(|s| s * s).sum::<f32>().max(1e-9);
    let mut notes: Vec<(u32, f32)> = (1..=40)
        .map(|n| {
            let step = TAU * (n * 100) as f32 / 48_000.0;
            let (mut re, mut im) = (0.0, 0.0);
            for (i, sample) in samples.iter().enumerate() {
                re += sample * (step * i as f32).cos();
                im += sample * (step * i as f32).sin();
            }
            (
                n * 100,
                2.0 * (re * re + im * im) / samples.len() as f32 / total,
            )
        })
        .collect();
    notes.sort_by(|a, b| b.1.total_cmp(&a.1));
    notes
        .iter()
        .take(2)
        .map(|(note, share)| format!("{note} Hz {:.0}%", share * 100.0))
        .collect::<Vec<_>>()
        .join(", ")
}
