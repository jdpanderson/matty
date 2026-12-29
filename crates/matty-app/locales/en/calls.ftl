# Voice calls, from Mattermost's Calls plugin.
call-start = Start a call
call-join = Join call
call-people = { $count ->
    [one] 1 person in the call
   *[other] { $count } people in the call
}
call-bar = Voice call
call-connecting = Connecting…
call-reconnecting = Reconnecting…
call-alone = Nobody else is here yet
call-you = You
call-mute = Mute
call-unmute = Unmute
call-leave = Leave
call-speaking = { $name }, speaking
call-muted = { $name }, muted
call-more = +{ $count }
call-post-going = A voice call is going on.
call-post-own = You are in this voice call.
call-post-ended = This voice call has ended.
call-refused = The server would not let you into the call: { $reason }
call-lost = The call was lost: { $reason }
call-failed = Could not start the call: { $reason }
call-closed = The call ended.
call-host-muted = The host muted you.
call-no-microphone = Could not open the microphone, so nobody can hear you: { $reason }
call-no-speakers = Could not play the call's sound: { $reason }
