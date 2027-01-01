use postcard::ser_flavors::Flavor;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::ProtocolError;

/// Current wire protocol major version (breaking changes increment major).
pub const PROTOCOL_MAJOR: u16 = 1;

/// Current wire protocol minor version (additive backward-compatible changes increment minor).
pub const PROTOCOL_MINOR: u16 = 13;

/// Four-byte envelope magic identifying Termoth IPC frames.
pub const MAGIC: [u8; 4] = *b"TMTH";

/// Hard upper bound for a single encoded frame payload (16 MiB) to prevent memory DoS.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Fixed byte length of the wire frame header (`u32 LE` payload length + `u8` lane).
pub const FRAME_HEADER_LEN: usize = 5;

/// Fixed byte length of the wire envelope header (`magic: [u8; 4]` + `proto_major: u16 LE` +
/// `proto_minor: u16 LE` + `req_id: u64 LE`).
pub const ENVELOPE_HEADER_LEN: usize = 16;

/// Priority and traffic-isolation lane carried in each binary frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Lane {
    /// Latency-critical user input, resize, and pane lifecycle control commands.
    ControlInput = 0,
    /// Incremental terminal grid updates and frame acknowledgments.
    RenderDelta = 1,
    /// Status transitions, approvals, and external hook notifications.
    EventsHooks = 2,
    /// Full terminal grid snapshots sent on attach or resync.
    Snapshot = 3,
}

impl Lane {
    /// Returns the wire byte representation of this lane.
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

impl TryFrom<u8> for Lane {
    type Error = ProtocolError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::ControlInput),
            1 => Ok(Self::RenderDelta),
            2 => Ok(Self::EventsHooks),
            3 => Ok(Self::Snapshot),
            other => Err(ProtocolError::InvalidLane(other)),
        }
    }
}

/// Fixed 5-byte binary frame prefix (`u32 LE` payload byte length + `u8` lane id).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FrameHeader {
    pub payload_len: u32,
    pub lane: Lane,
}

impl FrameHeader {
    /// Constructs a validated frame header, rejecting lengths above [`MAX_FRAME_BYTES`].
    pub fn new(payload_len: usize, lane: Lane) -> Result<Self, ProtocolError> {
        if payload_len > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                len: payload_len,
                max: MAX_FRAME_BYTES,
            });
        }
        let len_u32 = u32::try_from(payload_len).map_err(|_| ProtocolError::FrameTooLarge {
            len: payload_len,
            max: MAX_FRAME_BYTES,
        })?;
        Ok(Self {
            payload_len: len_u32,
            lane,
        })
    }

    /// Serializes the frame header to 5 wire bytes (`u32 LE` + `u8`).
    pub const fn encode(self) -> [u8; FRAME_HEADER_LEN] {
        let len = self.payload_len.to_le_bytes();
        [len[0], len[1], len[2], len[3], self.lane.as_u8()]
    }

    /// Parses and validates a 5-byte wire header before any payload buffer allocation.
    pub fn decode(bytes: [u8; FRAME_HEADER_LEN]) -> Result<Self, ProtocolError> {
        let payload_len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let len_usize = usize::try_from(payload_len).map_err(|_| ProtocolError::FrameTooLarge {
            len: usize::MAX,
            max: MAX_FRAME_BYTES,
        })?;
        if len_usize > MAX_FRAME_BYTES {
            return Err(ProtocolError::FrameTooLarge {
                len: len_usize,
                max: MAX_FRAME_BYTES,
            });
        }
        let lane = Lane::try_from(bytes[4])?;
        Ok(Self { payload_len, lane })
    }

    /// Parses and validates the leading 5 bytes of a wire buffer.
    pub fn decode_slice(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let header_slice = bytes
            .get(..FRAME_HEADER_LEN)
            .ok_or(ProtocolError::TruncatedHeader {
                expected: FRAME_HEADER_LEN,
                actual: bytes.len(),
            })?;
        let header_bytes: [u8; FRAME_HEADER_LEN] =
            header_slice
                .try_into()
                .map_err(|_| ProtocolError::TruncatedHeader {
                    expected: FRAME_HEADER_LEN,
                    actual: bytes.len(),
                })?;
        Self::decode(header_bytes)
    }
}

/// Fixed 16-byte envelope metadata prefix validated before deserializing `postcard` payload `T`.
///
/// Wire layout: `[magic: [u8; 4]][proto_major: u16 LE][proto_minor: u16 LE][req_id: u64 LE]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnvelopeHeader {
    pub magic: [u8; 4],
    pub proto_major: u16,
    pub proto_minor: u16,
    pub req_id: u64,
}

impl EnvelopeHeader {
    /// Constructs an envelope header with the canonical [`MAGIC`], [`PROTOCOL_MAJOR`], and
    /// [`PROTOCOL_MINOR`].
    pub const fn new(req_id: u64) -> Self {
        Self {
            magic: MAGIC,
            proto_major: PROTOCOL_MAJOR,
            proto_minor: PROTOCOL_MINOR,
            req_id,
        }
    }

    /// Serializes the envelope header to 16 fixed little-endian wire bytes.
    pub const fn encode(self) -> [u8; ENVELOPE_HEADER_LEN] {
        let major = self.proto_major.to_le_bytes();
        let minor = self.proto_minor.to_le_bytes();
        let req = self.req_id.to_le_bytes();
        [
            self.magic[0],
            self.magic[1],
            self.magic[2],
            self.magic[3],
            major[0],
            major[1],
            minor[0],
            minor[1],
            req[0],
            req[1],
            req[2],
            req[3],
            req[4],
            req[5],
            req[6],
            req[7],
        ]
    }

    /// Parses 16 fixed little-endian wire bytes into an [`EnvelopeHeader`].
    pub const fn decode(bytes: [u8; ENVELOPE_HEADER_LEN]) -> Self {
        Self {
            magic: [bytes[0], bytes[1], bytes[2], bytes[3]],
            proto_major: u16::from_le_bytes([bytes[4], bytes[5]]),
            proto_minor: u16::from_le_bytes([bytes[6], bytes[7]]),
            req_id: u64::from_le_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                bytes[15],
            ]),
        }
    }

    /// Parses the leading 16 bytes of a frame payload into an [`EnvelopeHeader`].
    pub fn decode_slice(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let slice = bytes
            .get(..ENVELOPE_HEADER_LEN)
            .ok_or(ProtocolError::TruncatedPayload {
                expected: ENVELOPE_HEADER_LEN,
                actual: bytes.len(),
            })?;
        let raw: [u8; ENVELOPE_HEADER_LEN] =
            slice
                .try_into()
                .map_err(|_| ProtocolError::TruncatedPayload {
                    expected: ENVELOPE_HEADER_LEN,
                    actual: bytes.len(),
                })?;
        Ok(Self::decode(raw))
    }

    /// Validates magic bytes and major protocol compatibility.
    ///
    /// Minor version differences within the same [`PROTOCOL_MAJOR`] are accepted.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.magic != MAGIC {
            return Err(ProtocolError::InvalidMagic(self.magic));
        }
        if self.proto_major != PROTOCOL_MAJOR {
            return Err(ProtocolError::IncompatibleProtocol {
                expected_major: PROTOCOL_MAJOR,
                actual_major: self.proto_major,
                actual_minor: self.proto_minor,
            });
        }
        Ok(())
    }
}

/// Versioned protocol envelope carried inside each binary frame.
///
/// On the wire, the fixed 16-byte [`EnvelopeHeader`] precedes the `postcard`-encoded `payload`
/// so magic and major-version checks always execute before deserializing `T`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub magic: [u8; 4],
    pub proto_major: u16,
    pub proto_minor: u16,
    pub req_id: u64,
    pub payload: T,
}

impl<T> Envelope<T> {
    /// Wraps `payload` with the canonical [`MAGIC`], [`PROTOCOL_MAJOR`], and [`PROTOCOL_MINOR`].
    pub const fn new(req_id: u64, payload: T) -> Self {
        Self {
            magic: MAGIC,
            proto_major: PROTOCOL_MAJOR,
            proto_minor: PROTOCOL_MINOR,
            req_id,
            payload,
        }
    }

    /// Extracts the fixed [`EnvelopeHeader`] metadata for this envelope.
    pub const fn header(&self) -> EnvelopeHeader {
        EnvelopeHeader {
            magic: self.magic,
            proto_major: self.proto_major,
            proto_minor: self.proto_minor,
            req_id: self.req_id,
        }
    }

    /// Validates magic bytes and major protocol compatibility.
    ///
    /// Minor version differences within the same [`PROTOCOL_MAJOR`] are accepted.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        self.header().validate()
    }
}

struct BoundedFrameFlavor<'a> {
    buf: &'a mut Vec<u8>,
    max_total: usize,
    overflow_payload_len: &'a mut Option<usize>,
}

impl Flavor for BoundedFrameFlavor<'_> {
    type Output = ();

    fn try_extend(&mut self, data: &[u8]) -> postcard::Result<()> {
        let new_len = self.buf.len().saturating_add(data.len());
        if new_len > self.max_total {
            *self.overflow_payload_len = Some(new_len.saturating_sub(FRAME_HEADER_LEN));
            return Err(postcard::Error::SerializeBufferFull);
        }
        self.buf.extend_from_slice(data);
        Ok(())
    }

    fn try_push(&mut self, data: u8) -> postcard::Result<()> {
        let new_len = self.buf.len().saturating_add(1);
        if new_len > self.max_total {
            *self.overflow_payload_len = Some(new_len.saturating_sub(FRAME_HEADER_LEN));
            return Err(postcard::Error::SerializeBufferFull);
        }
        self.buf.push(data);
        Ok(())
    }

    fn finalize(self) -> postcard::Result<Self::Output> {
        Ok(())
    }
}

/// Encodes an [`Envelope`] into a framed binary buffer:
/// `[FrameHeader (5B)][EnvelopeHeader (16B)][postcard T]`.
///
/// Enforces [`MAX_FRAME_BYTES`] directly during serialization into a single buffer to avoid
/// double allocation and unbounded memory growth on oversized payloads.
pub fn encode_frame<T: Serialize>(
    lane: Lane,
    envelope: &Envelope<T>,
) -> Result<Vec<u8>, ProtocolError> {
    let max_total = FRAME_HEADER_LEN.saturating_add(MAX_FRAME_BYTES);
    let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + ENVELOPE_HEADER_LEN + 64);
    frame.extend_from_slice(&[0u8; FRAME_HEADER_LEN]);
    frame.extend_from_slice(&envelope.header().encode());

    let mut overflow_payload_len = None;
    let flavor = BoundedFrameFlavor {
        buf: &mut frame,
        max_total,
        overflow_payload_len: &mut overflow_payload_len,
    };
    if let Err(err) = postcard::serialize_with_flavor::<T, _, ()>(&envelope.payload, flavor) {
        if let Some(len) = overflow_payload_len {
            return Err(ProtocolError::FrameTooLarge {
                len,
                max: MAX_FRAME_BYTES,
            });
        }
        return Err(ProtocolError::Codec(err));
    }

    let payload_len = frame.len().saturating_sub(FRAME_HEADER_LEN);
    let header = FrameHeader::new(payload_len, lane)?;
    if let Some(header_slot) = frame.get_mut(..FRAME_HEADER_LEN) {
        header_slot.copy_from_slice(&header.encode());
    }
    Ok(frame)
}

/// Decodes and validates a framed payload whose [`FrameHeader`] was already read and checked.
///
/// Validates [`MAGIC`] and [`PROTOCOL_MAJOR`] from the leading fixed 16-byte [`EnvelopeHeader`]
/// **before** attempting `postcard` deserialization of `T`.
///
/// Within the same [`PROTOCOL_MAJOR`], trailing bytes after `T` inside the framed payload are
/// tolerated when `proto_minor > PROTOCOL_MINOR` to support additive minor-version evolution,
/// while trailing bytes on `proto_minor <= PROTOCOL_MINOR` are rejected with
/// [`ProtocolError::TrailingBytes`].
pub fn decode_payload<T: DeserializeOwned>(
    header: FrameHeader,
    payload: &[u8],
) -> Result<Envelope<T>, ProtocolError> {
    let expected =
        usize::try_from(header.payload_len).map_err(|_| ProtocolError::FrameTooLarge {
            len: usize::MAX,
            max: MAX_FRAME_BYTES,
        })?;
    if expected > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            len: expected,
            max: MAX_FRAME_BYTES,
        });
    }
    if payload.len() < expected {
        return Err(ProtocolError::TruncatedPayload {
            expected,
            actual: payload.len(),
        });
    }
    if payload.len() > expected {
        return Err(ProtocolError::TrailingBytes {
            extra: payload.len() - expected,
        });
    }

    let env_header = EnvelopeHeader::decode_slice(payload)?;
    env_header.validate()?;

    let body = payload
        .get(ENVELOPE_HEADER_LEN..)
        .ok_or(ProtocolError::TruncatedPayload {
            expected: ENVELOPE_HEADER_LEN,
            actual: payload.len(),
        })?;
    let (decoded_payload, rest): (T, &[u8]) = postcard::take_from_bytes(body)?;
    let allow_additive_trailing = env_header.proto_minor > PROTOCOL_MINOR;
    if !rest.is_empty() && !allow_additive_trailing {
        return Err(ProtocolError::TrailingBytes { extra: rest.len() });
    }

    Ok(Envelope {
        magic: env_header.magic,
        proto_major: env_header.proto_major,
        proto_minor: env_header.proto_minor,
        req_id: env_header.req_id,
        payload: decoded_payload,
    })
}

/// Decodes a complete binary frame (`FrameHeader` + `EnvelopeHeader` + `postcard` payload)
/// and validates envelope metadata before deserializing `T`.
pub fn decode_frame<T: DeserializeOwned>(
    frame: &[u8],
) -> Result<(Lane, Envelope<T>), ProtocolError> {
    let header = FrameHeader::decode_slice(frame)?;
    let payload = frame
        .get(FRAME_HEADER_LEN..)
        .ok_or(ProtocolError::TruncatedHeader {
            expected: FRAME_HEADER_LEN,
            actual: frame.len(),
        })?;
    let envelope = decode_payload(header, payload)?;
    Ok((header.lane, envelope))
}
