// SPDX-License-Identifier: AGPL-3.0-only
//! 4alldb wire protocol (FR-55, `docs/spec/protocol.md`): 9-byte header + payload.

/// Protocol version spoken by this crate.
pub const PROTOCOL_VERSION: u32 = 1;
/// Maximum payload of one frame (8 MiB).
pub const MAX_PAYLOAD: u32 = 8 << 20;
/// Header size in bytes.
pub const HEADER_LEN: usize = 9;

/// Frame types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Client greeting.
    Hello = 0x01,
    /// Server greeting.
    HelloAck = 0x02,
    /// Credentials.
    Auth = 0x03,
    /// Statement.
    Query = 0x10,
    /// Binary bytes.
    Data = 0x20,
    /// End of a binary stream.
    End = 0x21,
    /// Server ready to receive a binary.
    UploadReady = 0x22,
    /// Bytes durably stored so far.
    Ack = 0x23,
    /// Download metadata.
    DownloadStart = 0x24,
    /// Resume an interrupted upload.
    Resume = 0x25,
    /// Batch of result rows.
    Result = 0x30,
    /// Final response.
    Done = 0x31,
    /// Error response.
    Error = 0x40,
    /// Cancel a request.
    Cancel = 0x50,
}

impl Kind {
    /// Decodes a type byte.
    pub fn from_u8(b: u8) -> Option<Kind> {
        Some(match b {
            0x01 => Kind::Hello,
            0x02 => Kind::HelloAck,
            0x03 => Kind::Auth,
            0x10 => Kind::Query,
            0x20 => Kind::Data,
            0x21 => Kind::End,
            0x22 => Kind::UploadReady,
            0x23 => Kind::Ack,
            0x24 => Kind::DownloadStart,
            0x25 => Kind::Resume,
            0x30 => Kind::Result,
            0x31 => Kind::Done,
            0x40 => Kind::Error,
            0x50 => Kind::Cancel,
            _ => return None,
        })
    }
}

/// One frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Type.
    pub kind: Kind,
    /// Request id (0 = connection level).
    pub request_id: u32,
    /// Payload (JSON, or raw bytes for DATA).
    pub payload: Vec<u8>,
}

/// Protocol errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    /// Unknown frame type.
    UnknownKind(u8),
    /// Payload above [`MAX_PAYLOAD`].
    TooLarge(u32),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::UnknownKind(k) => write!(f, "unknown frame type 0x{k:02x}"),
            ProtoError::TooLarge(n) => write!(f, "payload of {n} bytes exceeds {MAX_PAYLOAD}"),
        }
    }
}

impl std::error::Error for ProtoError {}

/// Parsed header: kind, request id, payload length.
pub fn parse_header(h: &[u8; HEADER_LEN]) -> Result<(Kind, u32, u32), ProtoError> {
    let kind = Kind::from_u8(h[0]).ok_or(ProtoError::UnknownKind(h[0]))?;
    let id = u32::from_be_bytes([h[1], h[2], h[3], h[4]]);
    let len = u32::from_be_bytes([h[5], h[6], h[7], h[8]]);
    if len > MAX_PAYLOAD {
        return Err(ProtoError::TooLarge(len));
    }
    Ok((kind, id, len))
}

impl Frame {
    /// Builds a frame.
    pub fn new(kind: Kind, request_id: u32, payload: Vec<u8>) -> Frame {
        Frame {
            kind,
            request_id,
            payload,
        }
    }

    /// Encodes header and payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.push(self.kind as u8);
        out.extend_from_slice(&self.request_id.to_be_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Decodes one frame from the start of `buf`; `Ok(None)` when more bytes are needed.
    /// Returns the frame and the bytes consumed.
    pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, ProtoError> {
        let Some(head) = buf.first_chunk::<HEADER_LEN>() else {
            return Ok(None);
        };
        let (kind, request_id, len) = parse_header(head)?;
        let end = HEADER_LEN + len as usize;
        let Some(payload) = buf.get(HEADER_LEN..end) else {
            return Ok(None);
        };
        Ok(Some((
            Frame {
                kind,
                request_id,
                payload: payload.to_vec(),
            },
            end,
        )))
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        reason = "test code: a failed unwrap/expect is the test failure"
    )]
    use super::*;

    const ALL: [Kind; 14] = [
        Kind::Hello,
        Kind::HelloAck,
        Kind::Auth,
        Kind::Query,
        Kind::Data,
        Kind::End,
        Kind::UploadReady,
        Kind::Ack,
        Kind::DownloadStart,
        Kind::Resume,
        Kind::Result,
        Kind::Done,
        Kind::Error,
        Kind::Cancel,
    ];

    // @id TEST-UNIT-proto-080 @fr FR-55 @type UNIT
    #[test]
    fn every_frame_type_round_trips_with_big_endian_header() {
        for (i, k) in ALL.iter().enumerate() {
            let f = Frame::new(
                *k,
                0x0102_0304 + i as u32,
                format!("{{\"n\":{i}}}").into_bytes(),
            );
            let bytes = f.encode();
            assert_eq!(bytes[0], *k as u8);
            assert_eq!(&bytes[1..5], &(0x0102_0304 + i as u32).to_be_bytes());
            assert_eq!(&bytes[5..9], &(f.payload.len() as u32).to_be_bytes());
            assert_eq!(
                Frame::decode(&bytes).unwrap(),
                Some((f.clone(), bytes.len()))
            );
            assert_eq!(
                Frame::decode(&bytes[..bytes.len() - 1]).unwrap(),
                None,
                "needs more bytes"
            );
            assert_eq!(Kind::from_u8(*k as u8), Some(*k));
        }
        assert_eq!(Kind::from_u8(0x99), None);
    }

    // @id TEST-UNIT-proto-081 @fr FR-55 @type UNIT
    #[test]
    fn oversized_or_unknown_frames_are_rejected_from_the_header_alone() {
        let mut h = [0u8; HEADER_LEN];
        h[0] = Kind::Query as u8;
        h[5..9].copy_from_slice(&(MAX_PAYLOAD + 1).to_be_bytes());
        assert_eq!(parse_header(&h), Err(ProtoError::TooLarge(MAX_PAYLOAD + 1)));
        assert_eq!(
            Frame::decode(&h),
            Err(ProtoError::TooLarge(MAX_PAYLOAD + 1)),
            "no payload needed to reject"
        );
        h[5..9].copy_from_slice(&MAX_PAYLOAD.to_be_bytes());
        assert!(parse_header(&h).is_ok());
        h[0] = 0x7f;
        assert_eq!(parse_header(&h), Err(ProtoError::UnknownKind(0x7f)));
    }

    // @id TEST-PROP-proto-082 @fr NFR-03 @type PROPERTY
    proptest::proptest! {
        #[test]
        fn decoding_arbitrary_bytes_never_panics(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..64)) {
            let _ = Frame::decode(&bytes);
        }
    }
}
