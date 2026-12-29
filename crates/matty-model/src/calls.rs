//! Voice calls going on in the user's channels, and who is in each, from
//! Mattermost's Calls plugin (`docs/calls.md`).

use std::collections::BTreeMap;

use matty_api::ws::RawEvent;
use matty_api::{CallChannel, CallState, CallsConfig};
use serde::Deserialize;

/// What the plugin's events start with.
const PREFIX: &str = "custom_com.mattermost.calls_";

/// Every call the user could join, and where they may start one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Calls {
    /// `None` on a server without calls.
    config: Option<CallsConfig>,
    enabled: BTreeMap<String, bool>,
    going: BTreeMap<String, Call>,
}

/// A call going on in a channel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Call {
    /// The call's id.
    pub id: String,
    /// When it started, in milliseconds since the epoch.
    pub start_at: i64,
    /// The post that announced it.
    pub post_id: String,
    /// Who is in it, in the order they came.
    pub people: Vec<Participant>,
}

/// One device in a call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Participant {
    /// The device's connection.
    pub session_id: String,
    /// Whose it is.
    pub user_id: String,
    /// Its microphone is on.
    pub unmuted: bool,
    /// They are talking.
    pub speaking: bool,
}

impl From<CallState> for Call {
    fn from(state: CallState) -> Self {
        let people = state.sessions.into_iter().map(|session| Participant {
            session_id: session.session_id,
            user_id: session.user_id,
            unmuted: session.unmuted,
            speaking: false,
        });
        Self {
            id: state.id,
            start_at: state.start_at,
            post_id: state.post_id,
            people: people.collect(),
        }
    }
}

impl Call {
    fn session(&mut self, session_id: &str) -> Option<&mut Participant> {
        self.people.iter_mut().find(|p| p.session_id == session_id)
    }
}

/// The fields of the plugin's events that matter here. The plugin spells
/// ids both ways.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Data {
    id: String,
    #[serde(alias = "channelID")]
    channel_id: String,
    start_at: i64,
    post_id: String,
    #[serde(alias = "userID")]
    user_id: String,
    session_id: String,
    /// A whole call, as JSON in a string.
    call: String,
}

impl Calls {
    /// Calls on a server with `config`, as it lists them in `channels`.
    pub fn new(config: CallsConfig, channels: Vec<CallChannel>) -> Self {
        let mut calls = Self {
            config: Some(config),
            ..Self::default()
        };
        for channel in channels {
            if let Some(enabled) = channel.enabled {
                calls.enabled.insert(channel.channel_id.clone(), enabled);
            }
            if let Some(call) = channel.call {
                calls.going.insert(channel.channel_id, call.into());
            }
        }
        calls
    }

    /// Whether `event` is one of the plugin's.
    pub fn is_event(event: &RawEvent) -> bool {
        event.event.starts_with(PREFIX)
    }

    /// Follows one of the plugin's events. Returns whether anything changed.
    pub fn apply(&mut self, event: &RawEvent) -> bool {
        let Some(name) = event.event.strip_prefix(PREFIX) else {
            return false;
        };
        let Ok(data) = Data::deserialize(&event.data) else {
            return false;
        };
        let channel_id = if data.channel_id.is_empty() {
            event.broadcast.channel_id.clone()
        } else {
            data.channel_id
        };
        if channel_id.is_empty() {
            return false;
        }
        match name {
            "channel_enable_voice" | "channel_disable_voice" => {
                let on = name == "channel_enable_voice";
                return self.enabled.insert(channel_id, on) != Some(on);
            }
            "call_start" => {
                let call = Call {
                    id: data.id,
                    start_at: data.start_at,
                    post_id: data.post_id,
                    people: Vec::new(),
                };
                return self.going.insert(channel_id, call.clone()) != Some(call);
            }
            "call_state" => {
                let Ok(state) = serde_json::from_str::<CallState>(&data.call) else {
                    return false;
                };
                let call = Call::from(state);
                return self.going.insert(channel_id, call.clone()) != Some(call);
            }
            "call_end" => return self.going.remove(&channel_id).is_some(),
            _ => {}
        }
        let Some(call) = self.going.get_mut(&channel_id) else {
            return false;
        };
        let before = call.people.clone();
        match name {
            "user_joined" if call.session(&data.session_id).is_none() => {
                call.people.push(Participant {
                    session_id: data.session_id,
                    user_id: data.user_id,
                    ..Participant::default()
                });
            }
            "user_left" => call.people.retain(|p| p.session_id != data.session_id),
            "user_muted" | "user_unmuted" => {
                if let Some(person) = call.session(&data.session_id) {
                    person.unmuted = name == "user_unmuted";
                    person.speaking &= person.unmuted;
                }
            }
            "user_voice_on" | "user_voice_off" => {
                if let Some(person) = call.session(&data.session_id) {
                    person.speaking = name == "user_voice_on";
                }
            }
            _ => {}
        }
        call.people != before
    }

    /// The call going on in a channel.
    pub fn in_channel(&self, channel_id: &str) -> Option<&Call> {
        self.going.get(channel_id)
    }

    /// The channel whose call going on the post `post_id` announced.
    pub fn announced_by(&self, post_id: &str) -> Option<&str> {
        let mut going = self.going.iter();
        going
            .find(|(_, call)| call.post_id == post_id)
            .map(|(channel_id, _)| channel_id.as_str())
    }

    /// Whether the user may start a call in a channel. The server has the
    /// last word: system admins may always, which this leaves out.
    pub fn can_start(&self, channel_id: &str, direct: bool) -> bool {
        let Some(config) = &self.config else {
            return false;
        };
        (direct || config.group_calls_allowed)
            && match self.enabled.get(channel_id) {
                Some(enabled) => *enabled,
                None => config.default_enabled,
            }
    }

    /// Everyone in a call, for their names and pictures.
    pub fn user_ids(&self) -> impl Iterator<Item = &str> {
        let people = self.going.values().flat_map(|call| &call.people);
        people.map(|person| person.user_id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn event(name: &str, data: Value) -> RawEvent {
        RawEvent {
            event: format!("{PREFIX}{name}"),
            data,
            ..RawEvent::default()
        }
    }

    fn calls(default_enabled: bool, group_calls_allowed: bool) -> Calls {
        let config = CallsConfig {
            default_enabled,
            group_calls_allowed,
        };
        let off = CallChannel {
            channel_id: "quiet".into(),
            enabled: Some(false),
            call: None,
        };
        Calls::new(config, vec![off])
    }

    #[test]
    fn follows_a_call_from_start_to_end() {
        let mut calls = calls(true, true);
        let mut send = |name: &str, data| calls.apply(&event(name, data));
        let start = json!({"id": "c1", "channelID": "town", "start_at": 5, "post_id": "p1"});
        assert!(send("call_start", start));
        let ada = json!({"channelID": "town", "user_id": "ada", "session_id": "s1"});
        assert!(send("user_joined", ada.clone()));
        assert!(!send("user_joined", ada), "the same device again");
        let voice = json!({"channelID": "town", "userID": "ada", "session_id": "s1"});
        assert!(send("user_unmuted", voice.clone()));
        assert!(send("user_voice_on", voice.clone()));
        assert!(send("user_muted", voice.clone()));
        let call = calls.in_channel("town").unwrap();
        assert_eq!((call.id.as_str(), call.start_at), ("c1", 5));
        assert_eq!(
            call.people,
            [Participant {
                session_id: "s1".into(),
                user_id: "ada".into(),
                unmuted: false,
                speaking: false,
            }],
            "muting ends speaking"
        );
        assert!(calls.apply(&event("user_left", voice)));
        assert!(calls.in_channel("town").unwrap().people.is_empty());
        assert!(calls.apply(&event("call_end", json!({"channelID": "town"}))));
        assert_eq!(calls.in_channel("town"), None);
    }

    #[test]
    fn reads_a_whole_call_and_the_channel_from_the_broadcast() {
        let mut calls = calls(true, true);
        let state = r#"{"id":"c1","start_at":7,"post_id":"p","sessions":[
            {"session_id":"s1","user_id":"ada","unmuted":true}]}"#;
        assert!(calls.apply(&event(
            "call_state",
            json!({"channel_id": "town", "call": state}),
        )));
        assert_eq!(calls.user_ids().collect::<Vec<_>>(), ["ada"]);
        let mut end = event("call_end", json!({}));
        assert!(!calls.apply(&end), "names no channel");
        end.broadcast.channel_id = "town".into();
        assert!(calls.apply(&end));
    }

    #[test]
    fn a_call_starts_only_where_the_server_allows_it() {
        assert!(calls(true, true).can_start("town", false));
        assert!(!calls(true, true).can_start("quiet", false));
        assert!(!calls(true, false).can_start("town", false), "no license");
        assert!(calls(true, false).can_start("dm", true));
        assert!(!calls(false, true).can_start("town", false), "test mode");
        assert!(!Calls::default().can_start("dm", true), "no plugin");
    }
}
