//! The Cast v2 wire format: length-prefixed protobuf `CastMessage`s carrying JSON payloads.
//!
//! Only the small part of the protocol needed to play a queue of songs on the Default Media
//! Receiver is implemented, and the protobuf encoding is done by hand since `CastMessage` is just
//! a handful of fields.

use std::io::{self, Read, Write};

use serde_json::{json, Value};

pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";

/// The receiver application that plays any URL, without needing to be registered with Google.
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";
pub const PLATFORM_RECEIVER: &str = "receiver-0";

/// Cast devices refuse messages larger than this.
const MAX_MESSAGE_SIZE: usize = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Message {
	pub source: String,
	pub destination: String,
	pub namespace: String,
	pub payload: String,
}

impl Message {
	pub fn new(source: &str, destination: &str, namespace: &str, payload: &Value) -> Self {
		Self {
			source: source.to_owned(),
			destination: destination.to_owned(),
			namespace: namespace.to_owned(),
			payload: payload.to_string(),
		}
	}

	pub fn json(&self) -> Option<Value> {
		serde_json::from_str(&self.payload).ok()
	}

	pub fn kind(&self) -> Option<String> {
		self.json()?.get("type")?.as_str().map(str::to_owned)
	}
}

fn write_varint(out: &mut Vec<u8>, mut value: u64) {
	loop {
		let byte = (value & 0x7f) as u8;
		value >>= 7;
		if value == 0 {
			out.push(byte);
			return;
		}
		out.push(byte | 0x80);
	}
}

fn read_varint(data: &[u8], cursor: &mut usize) -> Option<u64> {
	let mut value = 0u64;
	let mut shift = 0;
	loop {
		let byte = *data.get(*cursor)?;
		*cursor += 1;
		value |= ((byte & 0x7f) as u64).checked_shl(shift)?;
		if byte & 0x80 == 0 {
			return Some(value);
		}
		shift += 7;
		if shift > 63 {
			return None;
		}
	}
}

fn write_string_field(out: &mut Vec<u8>, field: u64, value: &str) {
	write_varint(out, (field << 3) | 2);
	write_varint(out, value.len() as u64);
	out.extend_from_slice(value.as_bytes());
}

fn write_enum_field(out: &mut Vec<u8>, field: u64, value: u64) {
	write_varint(out, field << 3);
	write_varint(out, value);
}

/// Encodes a message, including the 4 byte big-endian length that precedes it on the wire.
pub fn encode(message: &Message) -> Vec<u8> {
	let mut body = Vec::with_capacity(message.payload.len() + 96);
	write_enum_field(&mut body, 1, 0); // protocol_version: CASTV2_1_0
	write_string_field(&mut body, 2, &message.source);
	write_string_field(&mut body, 3, &message.destination);
	write_string_field(&mut body, 4, &message.namespace);
	write_enum_field(&mut body, 5, 0); // payload_type: STRING
	write_string_field(&mut body, 6, &message.payload);

	let mut framed = Vec::with_capacity(body.len() + 4);
	framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
	framed.extend_from_slice(&body);
	framed
}

/// Decodes the protobuf body of a message (without the length prefix). Binary payloads and
/// unknown fields are ignored.
pub fn decode(body: &[u8]) -> Option<Message> {
	let mut message = Message {
		source: String::new(),
		destination: String::new(),
		namespace: String::new(),
		payload: String::new(),
	};

	let mut cursor = 0;
	while cursor < body.len() {
		let key = read_varint(body, &mut cursor)?;
		let field = key >> 3;
		match key & 7 {
			0 => {
				read_varint(body, &mut cursor)?;
			}
			2 => {
				let length = read_varint(body, &mut cursor)? as usize;
				let end = cursor.checked_add(length)?;
				let bytes = body.get(cursor..end)?;
				cursor = end;
				let text = || String::from_utf8_lossy(bytes).into_owned();
				match field {
					2 => message.source = text(),
					3 => message.destination = text(),
					4 => message.namespace = text(),
					6 => message.payload = text(),
					_ => (),
				}
			}
			1 => cursor = cursor.checked_add(8)?,
			5 => cursor = cursor.checked_add(4)?,
			_ => return None,
		}
	}

	Some(message)
}

/// Reads messages from a stream that may deliver them in pieces and may time out in the middle
/// of one, so that the caller can do other work (heartbeats, commands) in between.
#[derive(Default)]
pub struct Reader {
	buffer: Vec<u8>,
}

pub enum ReadResult {
	Message(Message),
	/// Nothing (more) to read right now.
	Idle,
	Closed,
}

impl Reader {
	pub fn read<R: Read>(&mut self, stream: &mut R) -> io::Result<ReadResult> {
		loop {
			if let Some(message) = self.take()? {
				return Ok(ReadResult::Message(message));
			}

			let mut chunk = [0u8; 4096];
			match stream.read(&mut chunk) {
				Ok(0) => return Ok(ReadResult::Closed),
				Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
				Err(e)
					if matches!(
						e.kind(),
						io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
					) =>
				{
					return Ok(ReadResult::Idle)
				}
				Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
				Err(e) => return Err(e),
			}
		}
	}

	fn take(&mut self) -> io::Result<Option<Message>> {
		if self.buffer.len() < 4 {
			return Ok(None);
		}
		let length = u32::from_be_bytes([
			self.buffer[0],
			self.buffer[1],
			self.buffer[2],
			self.buffer[3],
		]) as usize;
		if length > MAX_MESSAGE_SIZE {
			return Err(io::Error::new(
				io::ErrorKind::InvalidData,
				"Cast message is too large",
			));
		}
		if self.buffer.len() < 4 + length {
			return Ok(None);
		}

		let body: Vec<u8> = self.buffer.drain(..4 + length).skip(4).collect();
		decode(&body)
			.map(Some)
			.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Malformed Cast message"))
	}
}

pub fn write_message<W: Write>(stream: &mut W, message: &Message) -> io::Result<()> {
	let bytes = encode(message);
	if bytes.len() > MAX_MESSAGE_SIZE + 4 {
		return Err(io::Error::new(
			io::ErrorKind::InvalidInput,
			"Cast message is too large",
		));
	}
	stream.write_all(&bytes)?;
	stream.flush()
}

// Payloads

pub fn connect_payload() -> Value {
	json!({ "type": "CONNECT", "origin": {}, "userAgent": "Polaris", "senderInfo": { "sdkType": 2 } })
}

pub fn close_payload() -> Value {
	json!({ "type": "CLOSE" })
}

pub fn ping_payload() -> Value {
	json!({ "type": "PING" })
}

pub fn pong_payload() -> Value {
	json!({ "type": "PONG" })
}

pub fn launch_payload(request_id: u32, app_id: &str) -> Value {
	json!({ "type": "LAUNCH", "requestId": request_id, "appId": app_id })
}

pub fn get_status_payload(request_id: u32) -> Value {
	json!({ "type": "GET_STATUS", "requestId": request_id })
}

pub fn stop_payload(request_id: u32, session_id: &str) -> Value {
	json!({ "type": "STOP", "requestId": request_id, "sessionId": session_id })
}

pub fn set_volume_payload(request_id: u32, level: Option<f64>, muted: Option<bool>) -> Value {
	let mut volume = serde_json::Map::new();
	if let Some(level) = level {
		volume.insert("level".to_owned(), json!(level.clamp(0.0, 1.0)));
	}
	if let Some(muted) = muted {
		volume.insert("muted".to_owned(), json!(muted));
	}
	json!({ "type": "SET_VOLUME", "requestId": request_id, "volume": volume })
}

/// One song of a queue, as the receiver needs to know it.
#[derive(Clone, Debug)]
pub struct QueueItem {
	pub url: String,
	pub content_type: String,
	pub duration: Option<f64>,
	pub title: Option<String>,
	pub artist: Option<String>,
	pub album: Option<String>,
	pub image_url: Option<String>,
}

impl QueueItem {
	fn to_json(&self) -> Value {
		let mut metadata = serde_json::Map::new();
		metadata.insert("metadataType".to_owned(), json!(3)); // Music track
		if let Some(title) = &self.title {
			metadata.insert("title".to_owned(), json!(title));
		}
		if let Some(artist) = &self.artist {
			metadata.insert("artist".to_owned(), json!(artist));
		}
		if let Some(album) = &self.album {
			metadata.insert("albumName".to_owned(), json!(album));
		}
		if let Some(image) = &self.image_url {
			metadata.insert("images".to_owned(), json!([{ "url": image }]));
		}

		let mut media = serde_json::Map::new();
		media.insert("contentId".to_owned(), json!(self.url));
		media.insert("contentType".to_owned(), json!(self.content_type));
		media.insert("streamType".to_owned(), json!("BUFFERED"));
		media.insert("metadata".to_owned(), Value::Object(metadata));
		if let Some(duration) = self.duration {
			media.insert("duration".to_owned(), json!(duration));
		}

		json!({ "autoplay": true, "preloadTime": 15, "media": media })
	}
}

pub fn queue_load_payload(
	request_id: u32,
	session_id: &str,
	items: &[QueueItem],
	start_index: usize,
	start_time: f64,
) -> Value {
	json!({
		"type": "QUEUE_LOAD",
		"requestId": request_id,
		"sessionId": session_id,
		"queueData": {
			"items": items.iter().map(QueueItem::to_json).collect::<Vec<_>>(),
			"startIndex": start_index,
			"repeatMode": "REPEAT_OFF",
		},
		"currentTime": start_time,
		"autoplay": true,
	})
}

pub fn queue_insert_payload(request_id: u32, media_session_id: i64, items: &[QueueItem]) -> Value {
	json!({
		"type": "QUEUE_INSERT",
		"requestId": request_id,
		"mediaSessionId": media_session_id,
		"items": items.iter().map(QueueItem::to_json).collect::<Vec<_>>(),
	})
}

pub fn media_command_payload(kind: &str, request_id: u32, media_session_id: i64) -> Value {
	json!({ "type": kind, "requestId": request_id, "mediaSessionId": media_session_id })
}

pub fn seek_payload(request_id: u32, media_session_id: i64, seconds: f64) -> Value {
	json!({
		"type": "SEEK",
		"requestId": request_id,
		"mediaSessionId": media_session_id,
		"currentTime": seconds.max(0.0),
		"resumeState": "PLAYBACK_START",
	})
}

#[cfg(test)]
mod test {
	use super::*;

	#[test]
	fn messages_survive_a_round_trip() {
		let message = Message::new(
			"sender-1",
			"receiver-0",
			NS_RECEIVER,
			&json!({ "type": "GET_STATUS", "requestId": 7, "text": "héllo \"quoted\"" }),
		);
		let bytes = encode(&message);
		let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
		assert_eq!(length, bytes.len() - 4);
		assert_eq!(decode(&bytes[4..]), Some(message));
	}

	#[test]
	fn long_payloads_need_multi_byte_lengths() {
		let message = Message::new(
			"a",
			"b",
			NS_MEDIA,
			&json!({ "padding": "x".repeat(40_000) }),
		);
		let bytes = encode(&message);
		assert_eq!(decode(&bytes[4..]), Some(message));
	}

	#[test]
	fn reader_reassembles_messages_split_across_reads() {
		struct Slow(Vec<u8>, usize);
		impl Read for Slow {
			fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
				if self.1 >= self.0.len() {
					return Err(io::ErrorKind::WouldBlock.into());
				}
				let n = 3.min(buf.len()).min(self.0.len() - self.1);
				buf[..n].copy_from_slice(&self.0[self.1..self.1 + n]);
				self.1 += n;
				Ok(n)
			}
		}

		let first = Message::new("a", "b", NS_HEARTBEAT, &ping_payload());
		let second = Message::new("c", "d", NS_MEDIA, &json!({ "type": "MEDIA_STATUS" }));
		let mut wire = encode(&first);
		wire.extend(encode(&second));

		let mut stream = Slow(wire, 0);
		let mut reader = Reader::default();
		let mut received = Vec::new();
		while let ReadResult::Message(m) = reader.read(&mut stream).unwrap() {
			received.push(m);
		}
		assert_eq!(received, vec![first, second]);
	}

	#[test]
	fn reader_rejects_oversized_messages() {
		let mut wire: &[u8] = &[0, 1, 0, 1, 0];
		assert!(Reader::default().read(&mut wire).is_err());
	}

	#[test]
	fn reader_reports_a_closed_stream() {
		let mut empty: &[u8] = &[];
		assert!(matches!(
			Reader::default().read(&mut empty).unwrap(),
			ReadResult::Closed
		));
	}

	#[test]
	fn decode_rejects_garbage() {
		assert_eq!(decode(&[0xff]), None);
		assert_eq!(decode(&[0x12, 0x40, 0x01]), None);
	}

	#[test]
	fn volume_is_clamped() {
		let payload = set_volume_payload(1, Some(3.0), Some(true));
		assert_eq!(payload["volume"]["level"], json!(1.0));
		assert_eq!(payload["volume"]["muted"], json!(true));
	}
}
