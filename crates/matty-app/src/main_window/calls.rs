//! The voice call the user is in: joining it, the bar along the bottom of
//! the window that stays while they look elsewhere, and leaving it
//! (`docs/calls.md`).

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use matty_calls::{CallEvent, Ended, Sound};
use matty_model::calls::{Calls, Participant};

use super::*;
use crate::calls::VoiceCalls;

/// How many people the bar names before it counts the rest.
const NAMED: usize = 6;

/// The call the user is in. Dropping it leaves.
pub(super) struct OwnCall {
    call: matty_calls::Call,
    /// The server the call is on, which may not be the shown one.
    server: String,
    channel_id: SharedString,
    title: SharedString,
    state: State,
    muted: bool,
    /// Who is in it, by name: the server may be another by now.
    people: Vec<(Participant, SharedString)>,
    _events: Task<()>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Connecting,
    Connected,
    Reconnecting,
}

/// A server's calls as they last were, by its data key.
pub(super) type ServerCalls = HashMap<String, Arc<Calls>>;

impl MainWindow {
    /// A server's calls changed.
    pub(super) fn calls_changed(
        &mut self,
        server: &str,
        calls: &Arc<Calls>,
        cx: &mut Context<Self>,
    ) {
        self.server_calls.insert(server.to_owned(), calls.clone());
        self.show_calls(cx);
    }

    /// Hands the shown server's calls to the views, and the user's own to
    /// the bar.
    pub(super) fn show_calls(&mut self, cx: &mut Context<Self>) {
        let shown = self.account_key(cx);
        let calls = shown
            .as_ref()
            .and_then(|key| self.server_calls.get(key))
            .cloned();
        if let Some(own) = &mut self.own_call
            && let Some(calls) = self.server_calls.get(&own.server)
        {
            let live = self
                .live
                .as_ref()
                .filter(|_| shown.as_ref() == Some(&own.server));
            let known: HashMap<_, _> = own
                .people
                .drain(..)
                .map(|(person, name)| (person.user_id, name))
                .collect();
            let people = calls.in_channel(&own.channel_id).into_iter();
            own.people = people
                .flat_map(|call| call.people.clone())
                .map(|person| {
                    let name = live
                        .and_then(|live| live.person_name(&person.user_id))
                        .or_else(|| known.get(&person.user_id).cloned())
                        .unwrap_or_default();
                    (person, name)
                })
                .collect();
        }
        let here = self
            .own_call
            .as_ref()
            .filter(|own| shown.as_ref() == Some(&own.server))
            .map(|own| own.channel_id.clone());
        let this = cx.weak_entity();
        cx.set_global(VoiceCalls::new(
            calls.unwrap_or_default(),
            here,
            Rc::new(move |channel_id, cx| {
                let this = this.clone();
                // After the click, whose view may be updating.
                cx.defer(move |cx| {
                    this.update(cx, |this, cx| this.join_call(channel_id, cx))
                        .ok();
                });
            }),
        ));
        cx.notify();
    }

    /// Joins or starts the call in a channel of the shown server, leaving
    /// the one the user is in.
    fn join_call(&mut self, channel_id: SharedString, cx: &mut Context<Self>) {
        let (Some(live), Some(server)) = (&self.live, self.account_key(cx)) else {
            return;
        };
        let Some(client) = live.client() else {
            return;
        };
        let title = live.channel_name(&channel_id).unwrap_or_default();
        self.own_call = None;
        let (call, events) = match matty_calls::join(client, channel_id.to_string(), Sound::Devices)
        {
            Ok(joined) => joined,
            Err(error) => {
                self.push_error(t!("call-failed", reason = error.to_string()), cx);
                return;
            }
        };
        let events = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this
                    .update(cx, |this, cx| this.call_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        self.own_call = Some(OwnCall {
            call,
            server,
            channel_id,
            title,
            state: State::Connecting,
            muted: true,
            people: Vec::new(),
            _events: events,
        });
        self.show_calls(cx);
    }

    fn call_event(&mut self, event: CallEvent, cx: &mut Context<Self>) {
        let Some(own) = &mut self.own_call else {
            return;
        };
        match event {
            CallEvent::Connected | CallEvent::Reconnected => own.state = State::Connected,
            CallEvent::Reconnecting => own.state = State::Reconnecting,
            CallEvent::Muted => {
                own.muted = true;
                self.push_error(t!("call-host-muted"), cx);
            }
            CallEvent::NoMicrophone(reason) => {
                own.muted = true;
                self.push_error(t!("call-no-microphone", reason = reason), cx);
            }
            CallEvent::NoSpeakers(reason) => {
                self.push_error(t!("call-no-speakers", reason = reason), cx);
            }
            CallEvent::Ended(ended) => {
                // This runs in the call's own task, which dropping it here
                // would cancel halfway.
                if let Some(own) = self.own_call.take() {
                    own._events.detach();
                }
                match ended {
                    Ended::Left => {}
                    Ended::Closed => self.push_error(t!("call-closed"), cx),
                    Ended::Refused(reason) => {
                        self.push_error(t!("call-refused", reason = reason), cx)
                    }
                    Ended::Lost(reason) => self.push_error(t!("call-lost", reason = reason), cx),
                }
                self.show_calls(cx);
            }
        }
        cx.notify();
    }

    fn toggle_call_muted(&mut self, cx: &mut Context<Self>) {
        if let Some(own) = &mut self.own_call {
            own.muted = !own.muted;
            own.call.set_muted(own.muted);
            cx.notify();
        }
    }

    fn leave_call(&mut self, cx: &mut Context<Self>) {
        self.own_call = None;
        self.show_calls(cx);
    }

    /// The bar along the bottom of the window while the user is in a call.
    pub(super) fn call_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let own = self.own_call.as_ref()?;
        let theme = UiTheme::read(cx).clone();
        let me = self.live.as_ref().map(|live| live.my_id().to_owned());
        let shown = self.account_key(cx).as_deref() == Some(own.server.as_str());
        let status = match own.state {
            State::Connecting => Some(t!("call-connecting")),
            State::Reconnecting => Some(t!("call-reconnecting")),
            State::Connected if own.people.len() == 1 => Some(t!("call-alone")),
            State::Connected => None,
        };
        let people = own.people.iter().take(NAMED).map(|(person, name)| {
            let mine = shown && me.as_ref() == Some(&person.user_id);
            let name = if mine { t!("call-you") } else { name.clone() };
            // Its own microphone answers the button at once.
            let unmuted = if mine { !own.muted } else { person.unmuted };
            let label = match (unmuted, person.speaking) {
                (false, _) => t!("call-muted", name = name.to_string()),
                (true, true) => t!("call-speaking", name = name.to_string()),
                (true, false) => name.clone(),
            };
            let ring = if person.speaking && unmuted {
                style::Palette::read(cx).online
            } else {
                theme.colors.muted
            };
            style::row(&theme, 1.)
                .id(style::id!("call.person.{}", person.session_id))
                .aria_label(label)
                .flex_shrink_0()
                .child(
                    div()
                        .rounded_full()
                        .p(px(2.))
                        .border(px(2.))
                        .border_color(ring)
                        .child(crate::avatars::small(
                            style::id!("call.face.{}", person.session_id),
                            &name,
                            &person.user_id,
                            cx,
                        )),
                )
                .child(name)
                .when(!unmuted, |row| {
                    row.child(muted_icon(LucideIcon::MicOff, metrics::ICON_SMALL, &theme))
                })
        });
        let more = own.people.len().saturating_sub(NAMED);
        let (mute, icon) = if own.muted {
            (t!("call-unmute"), LucideIcon::MicOff)
        } else {
            (t!("call-mute"), LucideIcon::Mic)
        };
        Some(
            div()
                .id("call-bar")
                .aria_label(t!("call-bar"))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_between()
                .gap(theme.space(3.))
                .min_h(scaled(&theme, metrics::HEADER_HEIGHT))
                .px(scaled(&theme, metrics::GUTTER))
                .bg(theme.colors.muted)
                .border_t(style::hairline())
                .border_color(theme.colors.border)
                .text(style::UI, theme.colors.foreground, &theme)
                .child(
                    style::row(&theme, 3.)
                        .min_w_0()
                        .overflow_hidden()
                        .child(
                            style::row(&theme, 1.5)
                                .flex_shrink_0()
                                .child(style::glyph(
                                    LucideIcon::Phone,
                                    metrics::ICON_SMALL,
                                    style::Palette::read(cx).online,
                                    &theme,
                                ))
                                .child(one_line(own.title.clone())),
                        )
                        .children(people)
                        .when(more > 0, |row| row.child(t!("call-more", count = more)))
                        .children(status.map(|status| {
                            one_line(status).text_color(theme.colors.muted_foreground)
                        })),
                )
                .child(
                    style::row(&theme, 2.)
                        .flex_shrink_0()
                        .child(
                            Button::new("call.mute")
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .aria_label(mute.clone())
                                .child(muted_icon(icon, metrics::ICON_SMALL, &theme))
                                .child(mute)
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_call_muted(cx))),
                        )
                        .child(
                            Button::new("call.leave")
                                .variant(ButtonVariant::Destructive)
                                .size(ButtonSize::Sm)
                                .aria_label(t!("call-leave"))
                                .child(t!("call-leave"))
                                .on_click(cx.listener(|this, _, _, cx| this.leave_call(cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}
