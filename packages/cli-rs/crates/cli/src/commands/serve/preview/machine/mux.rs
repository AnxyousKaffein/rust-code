//! `mux-v1` frame codec (TS `machine/mux.ts`, wire-v4): 5-byte header
//! `(kind << 4) | flags`, big-endian u32 channel id, then payload. Pure and
//! synchronous; the session that carries flow control lives in `ws.rs`.

pub(crate) const HEADER_LEN: usize = 5;
pub(crate) const MAX_PAYLOAD: usize = 65_514;
pub(crate) const CONTROL_CHANNEL: u32 = 1;
pub(crate) const MAX_CONTROL_MESSAGE: usize = 16 * 1024 * 1024;
pub(crate) const INITIAL_CONTROL_CREDIT: u64 = 256 * 1024;
pub(crate) const DEFAULT_CONTROL_CREDIT: u64 = 512 * 1024;
pub(crate) const MAX_WINDOW: u64 = 0xffff_ffff;
pub(crate) const MAX_REASON_BYTES: usize = 512;

pub(crate) const KIND_SETTINGS: u8 = 1;
pub(crate) const KIND_OPEN: u8 = 2;
pub(crate) const KIND_OPEN_ACK: u8 = 3;
pub(crate) const KIND_DATA: u8 = 4;
pub(crate) const KIND_WINDOW_UPDATE: u8 = 5;
pub(crate) const KIND_RESET: u8 = 6;
pub(crate) const KIND_GOAWAY: u8 = 7;

pub(crate) const FLAG_FIN: u8 = 0x01;
pub(crate) const FLAG_MSG_END: u8 = 0x02;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Frame {
    Settings(serde_json::Value),
    Open { channel_id: u32, open: serde_json::Value },
    OpenAck { channel_id: u32, ack: serde_json::Value },
    Data { channel_id: u32, fin: bool, msg_end: bool, payload: Vec<u8> },
    WindowUpdate { channel_id: u32, increment: u32 },
    Reset { channel_id: u32, code: u8, reason: Option<String> },
    GoAway { last_channel_id: u32, code: u8, reason: Option<String> },
}

fn pack(kind: u8, flags: u8, channel_id: u32, payload: &[u8]) -> Result<Vec<u8>, ()> {
    if payload.len() > MAX_PAYLOAD {
        return Err(());
    }
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(((kind & 0x0f) << 4) | (flags & 0x0f));
    out.extend_from_slice(&channel_id.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

fn json_bytes(value: &serde_json::Value) -> Vec<u8> {
    value.to_string().into_bytes()
}

fn reason_bytes(reason: &str) -> Result<Vec<u8>, ()> {
    let bytes = reason.as_bytes();
    if bytes.len() > MAX_REASON_BYTES { Err(()) } else { Ok(bytes.to_vec()) }
}

pub(crate) fn encode(frame: &Frame) -> Result<Vec<u8>, ()> {
    match frame {
        Frame::Settings(settings) => pack(KIND_SETTINGS, 0, 0, &json_bytes(settings)),
        Frame::Open { channel_id, open } => {
            if *channel_id < 2 {
                return Err(());
            }
            pack(KIND_OPEN, 0, *channel_id, &json_bytes(open))
        }
        Frame::OpenAck { channel_id, ack } => {
            if *channel_id < 2 {
                return Err(());
            }
            pack(KIND_OPEN_ACK, 0, *channel_id, &json_bytes(ack))
        }
        Frame::Data { channel_id, fin, msg_end, payload } => {
            if *channel_id < 1 || (*channel_id == CONTROL_CHANNEL && *fin) {
                return Err(());
            }
            let flags = (*fin as u8 * FLAG_FIN) | (*msg_end as u8 * FLAG_MSG_END);
            pack(KIND_DATA, flags, *channel_id, payload)
        }
        Frame::WindowUpdate { channel_id, increment } => {
            if *channel_id < 1 || *increment == 0 {
                return Err(());
            }
            pack(KIND_WINDOW_UPDATE, 0, *channel_id, &increment.to_be_bytes())
        }
        Frame::Reset { channel_id, code, reason } => {
            if *channel_id < 2 || *code > 6 {
                return Err(());
            }
            let mut payload = vec![*code];
            if let Some(reason) = reason {
                payload.extend_from_slice(&reason_bytes(reason)?);
            }
            pack(KIND_RESET, 0, *channel_id, &payload)
        }
        Frame::GoAway { last_channel_id, code, reason } => {
            if *code > 6 {
                return Err(());
            }
            let mut payload = Vec::with_capacity(5);
            payload.extend_from_slice(&last_channel_id.to_be_bytes());
            payload.push(*code);
            if let Some(reason) = reason {
                payload.extend_from_slice(&reason_bytes(reason)?);
            }
            pack(KIND_GOAWAY, 0, 0, &payload)
        }
    }
}

pub(crate) fn is_mux_frame(plaintext: &[u8]) -> bool {
    plaintext.len() >= HEADER_LEN && (1..=7).contains(&(plaintext[0] >> 4))
}

pub(crate) fn decode(plaintext: &[u8]) -> Result<Frame, ()> {
    if plaintext.len() < HEADER_LEN || plaintext.len() > HEADER_LEN + MAX_PAYLOAD {
        return Err(());
    }
    let kind = plaintext[0] >> 4;
    let flags = plaintext[0] & 0x0f;
    let channel_id = u32::from_be_bytes(plaintext[1..5].try_into().map_err(|_| ())?);
    let payload = &plaintext[HEADER_LEN..];
    let json = |bytes: &[u8]| -> Result<serde_json::Value, ()> {
        let text = std::str::from_utf8(bytes).map_err(|_| ())?;
        serde_json::from_str(text).map_err(|_| ())
    };
    match kind {
        KIND_SETTINGS => {
            if flags != 0 || channel_id != 0 {
                return Err(());
            }
            let value = json(payload)?;
            validate_settings(&value)?;
            Ok(Frame::Settings(value))
        }
        KIND_OPEN => {
            if flags != 0 || channel_id < 2 {
                return Err(());
            }
            Ok(Frame::Open { channel_id, open: json(payload)? })
        }
        KIND_OPEN_ACK => {
            if flags != 0 || channel_id < 2 {
                return Err(());
            }
            Ok(Frame::OpenAck { channel_id, ack: json(payload)? })
        }
        KIND_DATA => {
            if channel_id < 1 || flags & !(FLAG_FIN | FLAG_MSG_END) != 0 {
                return Err(());
            }
            let fin = flags & FLAG_FIN != 0;
            if channel_id == CONTROL_CHANNEL && fin {
                return Err(());
            }
            Ok(Frame::Data { channel_id, fin, msg_end: flags & FLAG_MSG_END != 0, payload: payload.to_vec() })
        }
        KIND_WINDOW_UPDATE => {
            if flags != 0 || channel_id < 1 || payload.len() != 4 {
                return Err(());
            }
            let increment = u32::from_be_bytes(payload.try_into().map_err(|_| ())?);
            if increment == 0 {
                return Err(());
            }
            Ok(Frame::WindowUpdate { channel_id, increment })
        }
        KIND_RESET => {
            if flags != 0 || channel_id < 2 || payload.is_empty() || payload.len() - 1 > MAX_REASON_BYTES {
                return Err(());
            }
            let code = payload[0];
            if code > 6 {
                return Err(());
            }
            let reason = if payload.len() == 1 {
                None
            } else {
                Some(std::str::from_utf8(&payload[1..]).map_err(|_| ())?.to_owned())
            };
            Ok(Frame::Reset { channel_id, code, reason })
        }
        KIND_GOAWAY => {
            if flags != 0 || channel_id != 0 || payload.len() < 5 || payload.len() - 5 > MAX_REASON_BYTES {
                return Err(());
            }
            let last_channel_id = u32::from_be_bytes(payload[..4].try_into().map_err(|_| ())?);
            let code = payload[4];
            if code > 6 {
                return Err(());
            }
            let reason = if payload.len() == 5 {
                None
            } else {
                Some(std::str::from_utf8(&payload[5..]).map_err(|_| ())?.to_owned())
            };
            Ok(Frame::GoAway { last_channel_id, code, reason })
        }
        _ => Err(()),
    }
}

fn validate_settings(value: &serde_json::Value) -> Result<(), ()> {
    let object = value.as_object().ok_or(())?;
    if object.get("version").and_then(serde_json::Value::as_i64) != Some(1) {
        return Err(());
    }
    let credit = object.get("controlCredit").and_then(serde_json::Value::as_u64).ok_or(())?;
    if !(INITIAL_CONTROL_CREDIT..=MAX_WINDOW).contains(&credit) {
        return Err(());
    }
    if let Some(max_bulk) = object.get("maxBulkPayload") {
        let max_bulk = max_bulk.as_u64().ok_or(())?;
        if max_bulk < 1024 || max_bulk as usize > MAX_PAYLOAD {
            return Err(());
        }
    }
    let channels = object.get("channels").and_then(serde_json::Value::as_array).ok_or(())?;
    if channels.iter().any(|c| !c.is_string()) {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn mux_v1_vectors() {
        // Valid vectors from packages/core/test/fixture/mux-v1-vectors.json (encode + decode).
        let settings = decode(&unhex("10000000007b2276657273696f6e223a312c22636f6e74726f6c437265646974223a3532343238382c226d617842756c6b5061796c6f6164223a36353531342c226368616e6e656c73223a5b2262756c6b2d72656164222c2262756c6b2d7772697465225d7d")).unwrap();
        assert_eq!(
            hex(&encode(&settings).unwrap()),
            "10000000007b2276657273696f6e223a312c22636f6e74726f6c437265646974223a3532343238382c226d617842756c6b5061796c6f6164223a36353531342c226368616e6e656c73223a5b2262756c6b2d72656164222c2262756c6b2d7772697465225d7d"
        );
        let open = decode(&unhex("20000000037b226b696e64223a2262756c6b2d72656164222c2270617468223a222f776f726b2f646174612e62696e222c2272616e6765223a7b226f6666736574223a302c226c656e677468223a313034383537367d2c22696e697469616c437265646974223a343139343330347d")).unwrap();
        assert_eq!(
            hex(&encode(&open).unwrap()),
            "20000000037b226b696e64223a2262756c6b2d72656164222c2270617468223a222f776f726b2f646174612e62696e222c2272616e6765223a7b226f6666736574223a302c226c656e677468223a313034383537367d2c22696e697469616c437265646974223a343139343330347d"
        );
        let open_w = decode(&unhex("20000000057b226b696e64223a2262756c6b2d7772697465222c2270617468223a222f776f726b2f6f75742e62696e222c226d6f6465223a227772697465222c22696e697469616c437265646974223a343039367d")).unwrap();
        assert_eq!(
            hex(&encode(&open_w).unwrap()),
            "20000000057b226b696e64223a2262756c6b2d7772697465222c2270617468223a222f776f726b2f6f75742e62696e222c226d6f6465223a227772697465222c22696e697469616c437265646974223a343039367d"
        );
        let ack = decode(&unhex("30000000037b226f6b223a747275652c22696e697469616c437265646974223a302c22696e666f223a7b2274797065223a2266696c65222c2273697a65223a313032342c226d74696d654d73223a313730303030303030303030307d7d")).unwrap();
        assert_eq!(
            hex(&encode(&ack).unwrap()),
            "30000000037b226f6b223a747275652c22696e697469616c437265646974223a302c22696e666f223a7b2274797065223a2266696c65222c2273697a65223a313032342c226d74696d654d73223a313730303030303030303030307d7d"
        );
        let ack_err = decode(&unhex("30000000037b226f6b223a66616c73652c22636f6465223a342c226d657373616765223a226e6f7420666f756e64222c2266734572726f72223a7b226b696e64223a226e6f745f666f756e64222c226d657373616765223a226d697373696e67227d7d")).unwrap();
        assert_eq!(
            hex(&encode(&ack_err).unwrap()),
            "30000000037b226f6b223a66616c73652c22636f6465223a342c226d657373616765223a226e6f7420666f756e64222c2266734572726f72223a7b226b696e64223a226e6f745f666f756e64222c226d657373616765223a226d697373696e67227d7d"
        );
        let data = decode(&unhex("42000000017b2274797065223a226673227d")).unwrap();
        assert_eq!(hex(&encode(&data).unwrap()), "42000000017b2274797065223a226673227d");
        let data_fin = decode(&unhex("4100000003")).unwrap();
        assert_eq!(hex(&encode(&data_fin).unwrap()), "4100000003");
        let data_both = decode(&unhex("43000000057b226f6b223a747275657d")).unwrap();
        assert_eq!(hex(&encode(&data_both).unwrap()), "43000000057b226f6b223a747275657d");
        let window = decode(&unhex("500000000300200000")).unwrap();
        assert_eq!(hex(&encode(&window).unwrap()), "500000000300200000");
        let reset = decode(&unhex("60000000070063616e63656c6c6564")).unwrap();
        assert_eq!(hex(&encode(&reset).unwrap()), "60000000070063616e63656c6c6564");
        let reset_plain = decode(&unhex("600000000704")).unwrap();
        assert_eq!(hex(&encode(&reset_plain).unwrap()), "600000000704");
        let goaway = decode(&unhex("700000000000000009066c696e6b2073757065727365646564")).unwrap();
        assert_eq!(hex(&encode(&goaway).unwrap()), "700000000000000009066c696e6b2073757065727365646564");
        for bad in [
            "10000000",
            "00000000017b7d",
            "01000000017b7d",
            "8000000001",
            "10000000017b7d",
            "11000000007b7d",
            "4000000000",
            "4100000001",
            "4400000003",
            "500000000100000000",
            "50000000010001",
            "600000000100",
            "6000000003ff",
            "70000000010000000006",
            "700000000000000001",
        ] {
            assert!(decode(&unhex(bad)).is_err(), "expected rejection: {bad}");
        }
    }
}
