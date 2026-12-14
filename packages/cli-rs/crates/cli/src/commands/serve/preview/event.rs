use std::borrow::Cow;
use std::collections::HashSet;
use std::time::Duration;

use futures_util::{StreamExt, stream};
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Bytes, Frame};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use hyper::{Response, StatusCode};
use opencode_api_types::{
    InvalidRequestError, TaggedError, V2EventServerConnected, V2EventServerConnectedData, js, tag,
};
use opencode_util::error;
use tokio::sync::broadcast;
use tokio::time::{MissedTickBehavior, interval};

use super::event_bus::EventBus;
use super::{PreviewBody, json};

include!(concat!(env!("OUT_DIR"), "/event-filters.rs"));

const HEARTBEAT: Bytes = Bytes::from_static(b": heartbeat\n\n");

pub(super) fn subscribe(query: Option<&str>, bus: &EventBus) -> error::Result<Response<PreviewBody>> {
    if let Some(message) = invalid_filter(query) {
        let (status, body) = json(
            StatusCode::BAD_REQUEST,
            InvalidRequestError {
                tag: InvalidRequestError::TAG.into(),
                message,
                kind: Some("Query".into()),
                field: None,
            },
        )?;
        return Ok(Response::builder()
            .status(status)
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(body).boxed_unsync())?);
    }
    let allowed = allowed_types(query);
    let event = V2EventServerConnected {
        id: format!("evt_{}", opencode_api::id::ascending()).into(),
        metadata: None,
        location: None,
        r#type: tag::ServerConnected,
        data: V2EventServerConnectedData { stream: Some(opencode_local::id::v4()) },
    };
    let connected = Frame::data(Bytes::from(format!("data: {}\n\n", serde_json::to_string(&event)?)));
    let receiver = bus.subscribe();
    let stream_id = event.data.stream.clone().unwrap_or_default();
    let directed = bus.attach_stream(&stream_id);
    // Guard lives in the unfold state; dropping the SSE stream drops the guard.
    struct StreamGuard {
        bus: EventBus,
        id: String,
    }
    impl Drop for StreamGuard {
        fn drop(&mut self) {
            self.bus.detach_stream(&self.id);
        }
    }
    let guard = StreamGuard { bus: bus.clone(), id: stream_id };
    let mut timer = interval(Duration::from_secs(15));
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Merge live bus events (filtered by `types`), directed space events (never
    // filtered, like TS `EventFeed` extension delivery) and the heartbeat.
    // Dropping the connection (including stdin EOF) drops all receivers/timer.
    let live = stream::unfold(
        (receiver, directed, timer, allowed, guard),
        |(mut receiver, mut directed, mut timer, allowed, guard)| async move {
            loop {
                tokio::select! {
                    biased;
                    received = directed.recv() => {
                        match received {
                            Ok(payload) => {
                                let frame = Frame::data(Bytes::from(format!("data: {payload}\n\n")));
                                return Some((Ok(frame), (receiver, directed, timer, allowed, guard)));
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => {}
                        }
                    }
                    received = receiver.recv() => {
                        match received {
                            Ok(payload) => {
                                if let Some(frame) = frame_for(&payload, allowed.as_ref()) {
                                    return Some((Ok(frame), (receiver, directed, timer, allowed, guard)));
                                }
                                // Filtered out: keep waiting for the next event.
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {
                                // Drop missed live events instead of stalling the stream.
                            }
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                    _ = timer.tick() => {
                        return Some((Ok(Frame::data(HEARTBEAT)), (receiver, directed, timer, allowed, guard)));
                    }
                }
            }
        },
    );
    let body = StreamBody::new(stream::iter([Ok(connected)]).chain(live)).boxed_unsync();
    Ok(Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(body)?)
}

/// `GET /api/experimental/session/:sessionID/log`: durable session log read.
/// The preview keeps no durable event log, so replay is empty and the stream
/// carries only the `log.synced` marker (no seq, empty watermark); with
/// `follow=true` live bus events for this aggregate continue to stream.
pub(super) fn session_log(
    query: Option<&str>,
    session_id: &str,
    bus: &EventBus,
) -> error::Result<Response<PreviewBody>> {
    let follow = query.unwrap_or("").split('&').any(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        decode_query_component(key) == "follow" && decode_query_component(value) == "true"
    });
    // The session row itself is durable event seq 0 in TS, so the watermark exists.
    let marker = serde_json::json!({ "type": "log.synced", "aggregateID": session_id, "seq": 0 });
    let first = Frame::data(Bytes::from(format!("data: {marker}\n\n")));
    let frames = if follow {
        let receiver = bus.subscribe();
        let aggregate = session_id.to_owned();
        let mut timer = interval(Duration::from_secs(15));
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let live = stream::unfold((receiver, timer, aggregate), |(mut receiver, mut timer, aggregate)| async move {
            loop {
                tokio::select! {
                    biased;
                    received = receiver.recv() => {
                        match received {
                            Ok(payload) => {
                                if belongs_to(&payload, &aggregate) {
                                    let frame = Frame::data(Bytes::from(format!("data: {payload}\n\n")));
                                    return Some((Ok(frame), (receiver, timer, aggregate)));
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => {}
                            Err(broadcast::error::RecvError::Closed) => return None,
                        }
                    }
                    _ = timer.tick() => {
                        return Some((Ok(Frame::data(HEARTBEAT)), (receiver, timer, aggregate)));
                    }
                }
            }
        });
        StreamBody::new(stream::iter([Ok(first)]).chain(live)).boxed_unsync()
    } else {
        StreamBody::new(stream::iter([Ok(first)])).boxed_unsync()
    };
    Ok(Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-cache, no-transform")
        .header("x-accel-buffering", "no")
        .header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(frames)?)
}

fn belongs_to(payload: &str, aggregate: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else { return false };
    if value.get("durable").and_then(|d| d.get("aggregateID")).and_then(serde_json::Value::as_str) == Some(aggregate) {
        return true;
    }
    value.get("data").and_then(|d| d.get("sessionID")).and_then(serde_json::Value::as_str) == Some(aggregate)
}

/// The set of event types the subscriber asked for, or `None` for unfiltered.
/// `rpc.` filters pass everything through (they are not produced by this preview).
fn allowed_types(query: Option<&str>) -> Option<HashSet<String>> {
    let mut set = HashSet::new();
    let mut any = false;
    for pair in query.unwrap_or("").split('&') {
        let Some((key, value)) = pair.split_once('=') else { continue };
        if decode_query_component(key) != "types" {
            continue;
        }
        any = true;
        let tag = decode_query_component(value);
        if !tag.starts_with("rpc.") {
            set.insert(tag.into_owned());
        }
    }
    if any { Some(set) } else { None }
}

fn frame_for(payload: &str, allowed: Option<&HashSet<String>>) -> Option<Frame<Bytes>> {
    if let Some(set) = allowed
        && !set.is_empty()
    {
        let value: serde_json::Value = serde_json::from_str(payload).ok()?;
        let tag = value.get("type").and_then(serde_json::Value::as_str)?;
        if !set.contains(tag) {
            return None;
        }
    }
    Some(Frame::data(Bytes::from(format!("data: {payload}\n\n"))))
}

fn invalid_filter(query: Option<&str>) -> Option<String> {
    let mut filters = query?
        .split('&')
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .filter(|(key, _)| decode_query_component(key) == "types")
        .map(|(_, value)| decode_query_component(value));
    let bad = filters.by_ref().position(|tag| !tag.starts_with("rpc.") && !FILTER_TYPES.contains(&tag.as_ref()))?;
    let single = bad == 0 && filters.next().is_none();
    let expected = FILTER_TYPES.iter().map(|tag| format!("{tag:?}")).collect::<Vec<_>>().join(" | ");
    let issue = |path: &str| {
        format!("Expected {expected}\n  at {path}\nExpected a string matching template literal parts\n  at {path}")
    };
    let array = issue(&format!("[\"types\"][{bad}]"));
    // A single value tries both the scalar and the one-element array codec. The middleware then
    // caps the ASCII reason at 1,024 characters; preserve the count from the full message.
    let reason = if single { format!("{}\n{array}", issue("[\"types\"]")) } else { array };
    const LIMIT: usize = 1024;
    Some(if reason.len() <= LIMIT {
        reason
    } else {
        format!("{}... ({} more chars)", &reason[..LIMIT], reason.len() - LIMIT)
    })
}

fn decode_query_component(raw: &str) -> Cow<'_, str> {
    let value = if raw.contains('+') { Cow::Owned(raw.replace('+', " ")) } else { Cow::Borrowed(raw) };
    // Effect's router leaves the entire component as-is when percent decoding fails.
    if value.contains('%')
        && let Some(decoded) = js::decode_component(&value)
    {
        return Cow::Owned(decoded);
    }
    value
}

#[cfg(test)]
mod tests {
    use hyper::body::Body;

    use super::*;

    #[tokio::test]
    async fn first_data_frame_precedes_heartbeat() {
        let bus = EventBus::new();
        let mut body = subscribe(None, &bus).unwrap().into_body();
        let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        let payload = frame.strip_prefix(b"data: ").unwrap().strip_suffix(b"\n\n").unwrap();
        let connected: V2EventServerConnected = serde_json::from_slice(payload).unwrap();
        assert!(connected.id.as_str().starts_with("evt_"));
        assert!(connected.data.stream.is_some());
        assert_eq!(body.frame().await.unwrap().unwrap().into_data().unwrap(), HEARTBEAT);
        assert!(!body.is_end_stream());
    }

    #[tokio::test]
    async fn bus_events_reach_subscriber_and_respect_filter() {
        let bus = EventBus::new();
        let mut body = subscribe(Some("types=session.step.started"), &bus).unwrap().into_body();
        let _first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        bus.publish(r#"{"type":"session.text.delta","data":{"delta":"x"}}"#.into());
        bus.publish(r#"{"type":"session.step.started","data":{}}"#.into());
        // The filtered-out delta is skipped; the started frame arrives next.
        let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert!(String::from_utf8_lossy(&frame).contains("session.step.started"));
    }

    #[test]
    fn query_accepts_server_and_rpc_types_but_not_delivery_only_types() {
        assert_eq!(invalid_filter(Some("types=session.created&types=rpc.")), None);
        assert_eq!(invalid_filter(Some("other=server.connected")), None);
        assert!(invalid_filter(Some("types=server.connected")).is_some());
        assert!(invalid_filter(Some("types=experimental.space.updated")).is_some());
        assert_ne!(invalid_filter(Some("types=invalid")), invalid_filter(Some("types=session.created&types=invalid")));
    }

    #[test]
    fn query_preserves_invalid_percent_escapes_as_one_component() {
        assert_eq!(invalid_filter(Some("%74ypes=%72pc.fixture")), None);
        assert!(invalid_filter(Some("types=%72pc.fixture%zz")).is_some());
        assert_eq!(invalid_filter(Some("types=rpc.fixture%zz")), None);
    }
}
