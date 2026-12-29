//! Voice calls as the channel and its messages show them: the header's
//! button and the message that announces a call (`docs/calls.md`). The
//! user's own call is the main window's (`main_window/calls.rs`).

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{AnyElement, App, Global, IntoElement as _, ParentElement as _, SharedString};
use matty_model::calls::Calls;

use crate::style::{self, ghost_icon, glyph, metrics, muted_icon, outline_sm};
use crate::t;
use crate::ui::button::{Button, ButtonSize, ButtonVariant};
use crate::ui::theme::UiTheme;
use gpui_icons::LucideIcon;

/// Joins the call in the channel of this id, starting it if there is none.
type Join = Rc<dyn Fn(SharedString, &mut App)>;

/// The shown server's calls. Set only where Matty can join one; views
/// observe it to redraw.
#[derive(Clone)]
pub struct VoiceCalls {
    calls: Arc<Calls>,
    /// The channel whose call the user is in.
    own: Option<SharedString>,
    join: Join,
}

impl Global for VoiceCalls {}

impl VoiceCalls {
    pub fn new(calls: Arc<Calls>, own: Option<SharedString>, join: Join) -> Self {
        Self { calls, own, join }
    }
}

/// What a channel's header offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Offer {
    /// Nothing: no calls here, or the user is in it.
    #[default]
    None,
    Start,
    /// A call with this many people in it.
    Join(usize),
}

pub fn offer(channel_id: &str, direct: bool, cx: &App) -> Offer {
    let Some(voice) = cx.try_global::<VoiceCalls>() else {
        return Offer::None;
    };
    if voice.own.as_deref() == Some(channel_id) {
        return Offer::None;
    }
    match voice.calls.in_channel(channel_id) {
        Some(call) => Offer::Join(call.people.len()),
        None if voice.calls.can_start(channel_id, direct) => Offer::Start,
        None => Offer::None,
    }
}

fn joins(channel_id: SharedString) -> impl Fn(&mut App) + 'static {
    move |cx| {
        if let Some(voice) = cx.try_global::<VoiceCalls>().cloned() {
            (voice.join)(channel_id.clone(), cx);
        }
    }
}

/// The header's button that starts or joins the channel's call.
pub fn header_button(channel_id: &SharedString, direct: bool, cx: &App) -> Option<AnyElement> {
    let theme = UiTheme::read(cx).clone();
    let join = joins(channel_id.clone());
    match offer(channel_id, direct, cx) {
        Offer::None => None,
        Offer::Start => Some(
            style::tipped(
                t!("call-start"),
                ghost_icon("channel.call", t!("call-start"))
                    .child(muted_icon(LucideIcon::Phone, metrics::ICON, &theme))
                    .on_click(move |_, _, cx| join(cx)),
            )
            .into_any_element(),
        ),
        Offer::Join(people) => {
            let tip = t!("call-people", count = people);
            let color = theme.colors.primary_foreground;
            Some(
                style::tipped(
                    tip.clone(),
                    Button::new("channel.call")
                        .variant(ButtonVariant::Default)
                        .size(ButtonSize::Sm)
                        .aria_label(format!("{}, {tip}", t!("call-join")))
                        .child(glyph(LucideIcon::Phone, metrics::ICON_SMALL, color, &theme))
                        .child(t!("call-join"))
                        .when(people > 0, |button| button.child(people.to_string()))
                        .on_click(move |_, _, cx| join(cx)),
                )
                .into_any_element(),
            )
        }
    }
}

/// What the message that announced a call says now, with a button to join
/// while the call goes on. `None` where Matty can't join calls.
pub fn announcement(post_id: &str, cx: &App) -> Option<AnyElement> {
    let voice = cx.try_global::<VoiceCalls>()?;
    let theme = UiTheme::read(cx).clone();
    let going = voice.calls.announced_by(post_id);
    let own = going.is_some() && voice.own.as_deref() == going;
    let text = match going {
        Some(_) if own => t!("call-post-own"),
        Some(_) => t!("call-post-going"),
        None => t!("call-post-ended"),
    };
    Some(
        style::row(&theme, 2.)
            .child(muted_icon(LucideIcon::Phone, metrics::ICON_SMALL, &theme))
            .child(text)
            .when_some(going.filter(|_| !own), |row, channel_id| {
                let join = joins(channel_id.to_owned().into());
                row.child(
                    outline_sm(crate::style::id!("post.{post_id}.call"), t!("call-join"))
                        .on_click(move |_, _, cx| join(cx)),
                )
            })
            .into_any_element(),
    )
}
