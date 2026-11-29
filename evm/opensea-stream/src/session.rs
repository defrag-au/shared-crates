//! One connection's protocol, with no socket: what to send when it opens, what each
//! frame means, and when to heartbeat or give up.
//!
//! A transport — a native WebSocket, a Worker's — owns the socket and the clock and
//! asks a [`Session`] what to do. That keeps the parts with rules in them here, where
//! they are tested without a network, and leaves each binding a few lines of plumbing:
//!
//! ```text
//! on open:        for frame in session.joins()? { socket.send(frame) }
//! on text frame:  match session.receive(&raw, now_ms) { Inbound::Event { .. } => …, _ => … }
//! on a timer:     match session.tick(now_ms)? {
//!                     Due::Heartbeat(frame) => socket.send(frame),
//!                     Due::Dead { .. }      => reconnect,
//!                     Due::Nothing          => {}
//!                 }
//! ```
//!
//! # When a connection is dead
//!
//! Phoenix presumes a socket dead without a heartbeat every 30 seconds, and the
//! stream's docs add the other half: reconnect if a reply has not arrived by the time
//! the next heartbeat is due. A frame of any kind after the heartbeat also proves the
//! socket alive, so only a heartbeat that went unanswered **and** a socket that said
//! nothing since is [`Due::Dead`].
//!
//! A session is one connection's. A reconnect starts a new one, which re-joins the
//! whole watch set and re-sends every filter — so a subscription is never left
//! silently unfiltered.

use crate::event::{EventStamp, StreamEvent};
use crate::filter::EventFilter;
use crate::frame::{Frame, FrameEvent, FrameHeader, Reply, ReplyStatus};
use crate::topic::Topic;

/// How often to prove the connection alive, and how long an unanswered heartbeat is
/// given before the connection is presumed dead.
pub const HEARTBEAT_MS: u64 = 30_000;

/// What a frame turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// An event, with the envelope it arrived in.
    Event {
        event: StreamEvent,
        stamp: EventStamp,
    },
    /// A request was refused. The only protocol frame worth surfacing: a wrong slug
    /// is accepted, so a refusal is the one time the socket says anything at all.
    Refused {
        topic: String,
        status: String,
        reason: String,
    },
    /// A reply, a heartbeat's answer, or any other frame that is not an event.
    Protocol,
    /// The frame would not parse. Skipped, not fatal: one malformed frame is not a
    /// reason to stop reading a live stream.
    Unreadable(String),
}

/// What the clock says to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    Nothing,
    /// Send this heartbeat frame.
    Heartbeat(String),
    /// The last heartbeat went unanswered and nothing has arrived since: reconnect.
    Dead {
        silent_ms: u64,
    },
}

/// One connection's protocol state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    watch: Vec<(Topic, EventFilter)>,
    next_ref: u64,
    /// When the connection opened, or last delivered any frame.
    heard_at: u64,
    /// When the last heartbeat went out, or the connection opened.
    beat_at: u64,
    /// The reference of a heartbeat not yet answered.
    unanswered: Option<String>,
}

impl Session {
    /// A session for a connection that opened at `now_ms`.
    pub fn new(watch: Vec<(Topic, EventFilter)>, now_ms: u64) -> Self {
        Self {
            watch,
            next_ref: 0,
            heard_at: now_ms,
            beat_at: now_ms,
            unanswered: None,
        }
    }

    /// The joins to send as the connection opens, in watch-set order.
    pub fn joins(&mut self) -> Result<Vec<String>, serde_json::Error> {
        self.watch
            .clone()
            .into_iter()
            .map(|(topic, filter)| Frame::join(topic, filter, self.take_ref()).to_wire())
            .collect()
    }

    /// Reads one text frame.
    pub fn receive(&mut self, raw: &str, now_ms: u64) -> Inbound {
        self.heard_at = now_ms;
        let header = match FrameHeader::from_wire(raw) {
            Ok(header) => header,
            Err(error) => return Inbound::Unreadable(error.to_string()),
        };
        if header.event == FrameEvent::Reply {
            if header.reference.is_some() && header.reference == self.unanswered {
                self.unanswered = None;
            }
            return refusal(raw).unwrap_or(Inbound::Protocol);
        }
        match (EventStamp::from_wire(raw), StreamEvent::from_wire(raw)) {
            (Ok(Some(stamp)), Ok(Some(event))) => Inbound::Event { event, stamp },
            (Ok(None), _) | (_, Ok(None)) => Inbound::Protocol,
            (Err(error), _) | (_, Err(error)) => Inbound::Unreadable(error.to_string()),
        }
    }

    /// What is due at `now_ms`.
    pub fn tick(&mut self, now_ms: u64) -> Result<Due, serde_json::Error> {
        let since_beat = now_ms.saturating_sub(self.beat_at);
        if since_beat < HEARTBEAT_MS {
            return Ok(Due::Nothing);
        }
        if self.unanswered.is_some() && self.heard_at < self.beat_at {
            return Ok(Due::Dead {
                silent_ms: now_ms.saturating_sub(self.heard_at),
            });
        }
        let reference = self.take_ref();
        let frame = Frame::heartbeat(reference.clone()).to_wire()?;
        self.unanswered = Some(reference);
        self.beat_at = now_ms;
        Ok(Due::Heartbeat(frame))
    }

    /// When the connection last delivered anything.
    pub fn heard_at(&self) -> u64 {
        self.heard_at
    }

    fn take_ref(&mut self) -> String {
        self.next_ref += 1;
        self.next_ref.to_string()
    }
}

/// A reply whose status is not `ok`, as a refusal.
fn refusal(raw: &str) -> Option<Inbound> {
    let frame = Frame::<Reply>::from_wire(raw).ok()?;
    let status = frame.payload.status.as_wire();
    if status == ReplyStatus::Ok.as_wire() {
        return None;
    }
    Some(Inbound::Refused {
        topic: frame.topic.as_wire(),
        status: status.to_string(),
        reason: frame
            .payload
            .response
            .reason
            .unwrap_or_else(|| "no reason given".to_string()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_type::EventType;

    const OPENED: u64 = 1_000_000;

    fn session() -> Session {
        Session::new(
            vec![
                (
                    Topic::collection("syndicate-1"),
                    EventFilter::only([EventType::ItemSold, EventType::ItemTransferred]),
                ),
                (Topic::collection("initiates-2"), EventFilter::All),
            ],
            OPENED,
        )
    }

    fn reply(reference: &str, status: &str) -> String {
        format!(
            r#"[null,"{reference}","phoenix","phx_reply",{{"status":"{status}","response":{{}}}}]"#
        )
    }

    #[test]
    fn the_watch_set_is_joined_in_order_with_its_filters() {
        let joins = session().joins().unwrap();
        assert_eq!(joins.len(), 2);
        assert_eq!(
            joins[0],
            r#"["1","1","collection:syndicate-1","phx_join",{"event_types":["item_sold","item_transferred"]}]"#
        );
        assert_eq!(
            joins[1],
            r#"["2","2","collection:initiates-2","phx_join",{}]"#
        );
    }

    #[test]
    fn nothing_is_due_inside_the_interval_and_a_heartbeat_is_after_it() {
        let mut session = session();
        session.joins().unwrap();
        assert_eq!(
            session.tick(OPENED + HEARTBEAT_MS - 1).unwrap(),
            Due::Nothing
        );
        match session.tick(OPENED + HEARTBEAT_MS).unwrap() {
            Due::Heartbeat(frame) => {
                assert_eq!(frame, r#"[null,"3","phoenix","heartbeat",{}]"#)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_answered_heartbeat_keeps_the_connection_alive() {
        let mut session = session();
        let Due::Heartbeat(_) = session.tick(OPENED + HEARTBEAT_MS).unwrap() else {
            panic!("expected a heartbeat");
        };
        assert_eq!(
            session.receive(&reply("1", "ok"), OPENED + HEARTBEAT_MS + 100),
            Inbound::Protocol
        );
        assert!(matches!(
            session.tick(OPENED + 2 * HEARTBEAT_MS).unwrap(),
            Due::Heartbeat(_)
        ));
    }

    #[test]
    fn an_unanswered_heartbeat_on_a_silent_socket_is_dead() {
        let mut session = session();
        session.tick(OPENED + HEARTBEAT_MS).unwrap();
        assert_eq!(
            session.tick(OPENED + 2 * HEARTBEAT_MS).unwrap(),
            Due::Dead {
                silent_ms: 2 * HEARTBEAT_MS
            }
        );
    }

    #[test]
    fn any_frame_after_the_heartbeat_proves_the_socket_alive() {
        let mut session = session();
        session.tick(OPENED + HEARTBEAT_MS).unwrap();
        // A reply to something else — a join's — still says the socket is there.
        session.receive(&reply("99", "ok"), OPENED + HEARTBEAT_MS + 5);
        assert!(matches!(
            session.tick(OPENED + 2 * HEARTBEAT_MS).unwrap(),
            Due::Heartbeat(_)
        ));
    }

    #[test]
    fn a_refused_request_is_surfaced() {
        let mut session = session();
        let raw = r#"[null,"1","collection:bad","phx_reply",{"status":"error","response":{"reason":"unmatched topic"}}]"#;
        assert_eq!(
            session.receive(raw, OPENED),
            Inbound::Refused {
                topic: "collection:bad".to_string(),
                status: "error".to_string(),
                reason: "unmatched topic".to_string(),
            }
        );
    }

    #[test]
    fn an_event_frame_decodes_with_its_stamp() {
        let raw = r##"["1",null,"collection:fluffberg-914662192","item_transferred",{"event_type":"item_transferred","version":1790486056000,"sent_at":"2026-09-27T05:14:16.723000Z","payload":{"chain":"robinhood","collection":{"slug":"fluffberg-914662192"},"event_timestamp":"2026-09-27T05:14:16.000000Z","from_account":{"address":"0x0000000000000000000000000000000000000000"},"item":{"nft_id":"robinhood/0x04f0f64654e0f6e4de613e1c9a80f1698508bb77/93","permalink":"https://opensea.io/item/robinhood/0x04f0f64654e0f6e4de613e1c9a80f1698508bb77/93","chain":{"name":"robinhood"},"metadata":{"name":"#93","description":null,"background_color":null,"image_url":null,"animation_url":null,"metadata_url":null,"traits":null}},"quantity":1,"to_account":{"address":"0xde7cff4ed6e4790a49785681bc923828d34d3baf"},"transaction":{"hash":"0xfdf4d2da069ca5d9f73e1bf71639cade8f5a233993f98c53e431f45a96fe81b0","timestamp":"1790486056"}}}]"##;
        match session().receive(raw, OPENED) {
            Inbound::Event { event, stamp } => {
                assert!(matches!(event, StreamEvent::ItemTransferred(_)));
                assert_eq!(stamp.event_type, EventType::ItemTransferred);
                assert_eq!(stamp.topic, Topic::collection("fluffberg-914662192"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn garbage_is_unreadable_not_fatal() {
        assert!(matches!(
            session().receive("not a frame", OPENED),
            Inbound::Unreadable(_)
        ));
    }
}
