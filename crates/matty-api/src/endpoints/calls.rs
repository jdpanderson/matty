//! Voice calls, from Mattermost's Calls plugin (`docs/calls.md`). The call
//! itself runs over the WebSocket and WebRTC, in `matty-calls`.

use reqwest::Method;
use serde::Deserialize;

use crate::{Client, Result};

/// The plugin's API, under `plugins/`.
const PLUGIN: &str = "com.mattermost.calls";

/// What the server allows, from the plugin's config.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub struct CallsConfig {
    /// Calls work in every channel that does not turn them off. While this
    /// is false, only system admins can start one.
    pub default_enabled: bool,
    /// Calls work outside direct messages too, which takes a license.
    pub group_calls_allowed: bool,
}

/// What the plugin knows of a channel. Channels it has no record of are
/// left out of [`Client::call_channels`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CallChannel {
    /// The channel.
    pub channel_id: String,
    /// Whether someone turned calls on or off here.
    pub enabled: Option<bool>,
    /// The call going on.
    pub call: Option<CallState>,
}

/// A call going on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CallState {
    /// The call's id.
    pub id: String,
    /// When it started, in milliseconds since the epoch.
    pub start_at: i64,
    /// The post that announced it.
    pub post_id: String,
    /// Who is in it: one entry for each device.
    pub sessions: Vec<CallSession>,
}

/// One device in a call.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CallSession {
    /// The device's connection.
    pub session_id: String,
    /// Whose it is.
    pub user_id: String,
    /// Its microphone is on.
    pub unmuted: bool,
    /// When the hand went up, or 0.
    pub raised_hand: i64,
}

impl Client {
    /// `GET plugins/com.mattermost.calls/config`. A server without calls
    /// answers 404 ([`ApiError::is_not_found`](crate::ApiError::is_not_found)).
    pub async fn calls_config(&self) -> Result<CallsConfig> {
        let url = self.plugin_url(&format!("{PLUGIN}/config"))?;
        self.json_at(Method::GET, url, &[], None::<&()>, &[]).await
    }

    /// `GET plugins/com.mattermost.calls/channels`: the user's channels with
    /// a call or a choice about calls.
    pub async fn call_channels(&self) -> Result<Vec<CallChannel>> {
        let url = self.plugin_url(&format!("{PLUGIN}/channels"))?;
        self.json_at(Method::GET, url, &[], None::<&()>, &[]).await
    }
}
