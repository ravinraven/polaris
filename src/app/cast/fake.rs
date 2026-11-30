//! A stand-in for a Chromecast device, speaking the Cast protocol over plain TCP, for tests.

use std::io::Write;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::protocol::{self as proto, Message, ReadResult, Reader};

pub const APP_SESSION: &str = "session-1";
pub const TRANSPORT: &str = "transport-1";

#[derive(Default)]
struct Shared {
	received: Vec<Message>,
	/// URLs of the queue the device holds, as it was last loaded.
	queue: Vec<String>,
	playing: Option<String>,
	volume: f64,
	muted: bool,
}

/// Handle to a fake device. The device goes away when this is dropped.
pub struct FakeDevice(Arc<Inner>);

impl std::ops::Deref for FakeDevice {
	type Target = Inner;
	fn deref(&self) -> &Inner {
		&self.0
	}
}

impl Drop for FakeDevice {
	fn drop(&mut self) {
		self.0.stopped.store(true, Ordering::SeqCst);
	}
}

pub struct Inner {
	pub address: SocketAddr,
	shared: Arc<Mutex<Shared>>,
	outgoing: Mutex<Vec<Sender<Message>>>,
	answer_launch: Arc<AtomicBool>,
	hang_up: Arc<AtomicBool>,
	stopped: Arc<AtomicBool>,
}

impl FakeDevice {
	pub fn start() -> Self {
		Self(Inner::start())
	}
}

impl Inner {
	fn start() -> Arc<Self> {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		listener.set_nonblocking(true).unwrap();
		let device = Arc::new(Self {
			address: listener.local_addr().unwrap(),
			shared: Arc::new(Mutex::new(Shared {
				volume: 1.0,
				..Default::default()
			})),
			outgoing: Default::default(),
			answer_launch: Arc::new(AtomicBool::new(true)),
			hang_up: Default::default(),
			stopped: Default::default(),
		});

		std::thread::spawn({
			let device = device.clone();
			move || {
				let media_session = Arc::new(AtomicI64::new(0));
				while !device.stopped.load(Ordering::SeqCst) {
					match listener.accept() {
						Ok((stream, _)) => {
							let (sender, receiver) = channel();
							device.outgoing.lock().unwrap().push(sender);
							let device = device.clone();
							let media_session = media_session.clone();
							std::thread::spawn(move || {
								device.serve(stream, receiver, media_session)
							});
						}
						Err(_) => std::thread::sleep(Duration::from_millis(20)),
					}
				}
			}
		});

		device
	}

	/// Does not answer LAUNCH requests, like a device whose media player never starts.
	pub fn ignore_launch(&self) {
		self.answer_launch.store(false, Ordering::SeqCst);
	}

	/// Closes every connection, as if the device was unplugged.
	pub fn hang_up(&self) {
		self.hang_up.store(true, Ordering::SeqCst);
	}

	pub fn received(&self) -> Vec<Message> {
		self.shared.lock().unwrap().received.clone()
	}

	/// Payloads of the received messages of one kind, oldest first.
	pub fn received_of(&self, kind: &str) -> Vec<Value> {
		self.received()
			.iter()
			.filter_map(Message::json)
			.filter(|p| p["type"] == kind)
			.collect()
	}

	/// URLs of the queue the device holds.
	pub fn queue(&self) -> Vec<String> {
		self.shared.lock().unwrap().queue.clone()
	}

	pub fn volume(&self) -> (f64, bool) {
		let shared = self.shared.lock().unwrap();
		(shared.volume, shared.muted)
	}

	pub fn wait_for_message(&self, kind: &str, count: usize) -> Vec<Value> {
		self.wait(|d| d.received_of(kind).len() >= count);
		self.received_of(kind)
	}

	pub fn wait(&self, condition: impl Fn(&Inner) -> bool) {
		let started = Instant::now();
		while !condition(self) {
			assert!(
				started.elapsed() < Duration::from_secs(10),
				"timed out waiting for the fake device"
			);
			std::thread::sleep(Duration::from_millis(20));
		}
	}

	/// Sends a message to the sender, as the media player would.
	pub fn send(&self, namespace: &str, payload: Value) {
		let message = Message::new(TRANSPORT, "*", namespace, &payload);
		for sender in self.outgoing.lock().unwrap().iter() {
			let _ = sender.send(message.clone());
		}
	}

	pub fn send_media_status(
		&self,
		url: &str,
		state: &str,
		idle_reason: Option<&str>,
		position: f64,
	) {
		let mut entry = json!({
			"mediaSessionId": 1,
			"playerState": state,
			"currentTime": position,
			"media": { "contentId": url, "duration": 200.0 },
		});
		if let Some(reason) = idle_reason {
			entry["idleReason"] = json!(reason);
		}
		self.send(
			proto::NS_MEDIA,
			json!({ "type": "MEDIA_STATUS", "status": [entry] }),
		);
	}

	fn receiver_status(&self, launched: bool) -> Value {
		let shared = self.shared.lock().unwrap();
		let applications = if launched {
			json!([{
				"appId": proto::DEFAULT_MEDIA_RECEIVER,
				"sessionId": APP_SESSION,
				"transportId": TRANSPORT,
			}])
		} else {
			json!([])
		};
		json!({
			"type": "RECEIVER_STATUS",
			"status": {
				"applications": applications,
				"volume": { "level": shared.volume, "muted": shared.muted },
			},
		})
	}

	fn serve(
		&self,
		mut stream: TcpStream,
		outgoing: Receiver<Message>,
		media_session: Arc<AtomicI64>,
	) {
		stream
			.set_read_timeout(Some(Duration::from_millis(20)))
			.unwrap();
		let mut reader = Reader::default();

		let reply = |stream: &mut TcpStream, source: &str, namespace: &str, payload: Value| {
			let message = Message::new(source, "*", namespace, &payload);
			let _ = stream.write_all(&proto::encode(&message));
		};

		loop {
			if self.stopped.load(Ordering::SeqCst) || self.hang_up.load(Ordering::SeqCst) {
				let _ = stream.shutdown(std::net::Shutdown::Both);
				return;
			}

			match outgoing.try_recv() {
				Ok(message) => {
					let _ = stream.write_all(&proto::encode(&message));
					continue;
				}
				Err(TryRecvError::Empty) => (),
				Err(TryRecvError::Disconnected) => return,
			}

			let message = match reader.read(&mut stream) {
				Ok(ReadResult::Message(m)) => m,
				Ok(ReadResult::Idle) => continue,
				Ok(ReadResult::Closed) | Err(_) => return,
			};
			self.shared.lock().unwrap().received.push(message.clone());

			let Some(payload) = message.json() else {
				continue;
			};
			let kind = payload["type"].as_str().unwrap_or("").to_owned();

			match (message.namespace.as_str(), kind.as_str()) {
				(proto::NS_HEARTBEAT, "PING") => reply(
					&mut stream,
					"receiver-0",
					proto::NS_HEARTBEAT,
					proto::pong_payload(),
				),
				(proto::NS_RECEIVER, "LAUNCH") if self.answer_launch.load(Ordering::SeqCst) => {
					let status = self.receiver_status(true);
					reply(&mut stream, "receiver-0", proto::NS_RECEIVER, status);
				}
				(proto::NS_RECEIVER, "SET_VOLUME") => {
					{
						let mut shared = self.shared.lock().unwrap();
						if let Some(level) = payload["volume"]["level"].as_f64() {
							shared.volume = level;
						}
						if let Some(muted) = payload["volume"]["muted"].as_bool() {
							shared.muted = muted;
						}
					}
					let status = self.receiver_status(true);
					reply(&mut stream, "receiver-0", proto::NS_RECEIVER, status);
				}
				(proto::NS_RECEIVER, "STOP") => {
					let status = self.receiver_status(false);
					reply(&mut stream, "receiver-0", proto::NS_RECEIVER, status);
				}
				(proto::NS_MEDIA, "QUEUE_LOAD") => {
					let queue = &payload["queueData"];
					let urls: Vec<String> = queue["items"]
						.as_array()
						.unwrap()
						.iter()
						.map(|i| i["media"]["contentId"].as_str().unwrap().to_owned())
						.collect();
					let start = queue["startIndex"].as_u64().unwrap() as usize;
					let current = urls[start].clone();
					{
						let mut shared = self.shared.lock().unwrap();
						shared.queue = urls;
						shared.playing = Some(current.clone());
					}
					let id = media_session.fetch_add(1, Ordering::SeqCst) + 1;
					reply(
						&mut stream,
						TRANSPORT,
						proto::NS_MEDIA,
						json!({ "type": "MEDIA_STATUS", "status": [{
							"mediaSessionId": id,
							"playerState": "PLAYING",
							"currentTime": payload["currentTime"],
							"media": { "contentId": current, "duration": 200.0 },
						}]}),
					);
				}
				(proto::NS_MEDIA, "QUEUE_INSERT") => {
					let urls = payload["items"]
						.as_array()
						.unwrap()
						.iter()
						.map(|i| i["media"]["contentId"].as_str().unwrap().to_owned());
					self.shared.lock().unwrap().queue.extend(urls);
				}
				(proto::NS_MEDIA, "PAUSE" | "PLAY" | "SEEK") => {
					let current = self
						.shared
						.lock()
						.unwrap()
						.playing
						.clone()
						.unwrap_or_default();
					let state = if kind == "PAUSE" { "PAUSED" } else { "PLAYING" };
					let position = payload["currentTime"].as_f64().unwrap_or(0.0);
					reply(
						&mut stream,
						TRANSPORT,
						proto::NS_MEDIA,
						json!({ "type": "MEDIA_STATUS", "status": [{
							"mediaSessionId": payload["mediaSessionId"],
							"playerState": state,
							"currentTime": position,
							"media": { "contentId": current, "duration": 200.0 },
						}]}),
					);
				}
				_ => (),
			}
		}
	}
}
