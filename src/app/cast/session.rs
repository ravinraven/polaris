//! One connection to one Cast device, playing a queue of songs.
//!
//! A session runs on its own thread. It starts the Default Media Receiver on the device, gives it
//! the first songs of the queue, keeps the queue topped up as songs get played (devices only
//! accept small messages, so a long playlist cannot be sent at once), and applies commands.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use log::{debug, warn};
use serde_json::Value;

use super::protocol::{self as proto, Message, QueueItem, ReadResult, Reader};
use super::transport::Connection;
use super::{Command, PlayerState, Status};

/// How many songs are handed to the device at once.
const WINDOW: usize = 10;
/// When this few songs (or fewer) are left in the device's queue, the next ones are added.
const TOP_UP_AT: usize = 3;

const TICK: Duration = Duration::from_millis(200);
const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
const SILENCE_LIMIT: Duration = Duration::from_secs(20);
const STATUS_POLL_EVERY: Duration = Duration::from_secs(3);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);

pub struct Params {
	pub address: SocketAddr,
	pub secure: bool,
	pub items: Arc<Vec<QueueItem>>,
	pub start_index: usize,
	pub start_time: f64,
	pub status: Arc<Mutex<Status>>,
	pub commands: Receiver<Command>,
}

/// How a session ended, when it was not because something went wrong.
#[derive(Debug, Eq, PartialEq)]
pub enum End {
	/// Someone asked for it to stop.
	Stopped,
	/// Every song of the queue has been played.
	Finished,
}

struct Link {
	connection: Connection,
	reader: Reader,
	sender: String,
	request_id: u32,
}

impl Link {
	fn send(&mut self, destination: &str, namespace: &str, payload: &Value) -> io::Result<()> {
		let message = Message::new(&self.sender, destination, namespace, payload);
		proto::write_message(&mut self.connection, &message)
	}

	fn next_id(&mut self) -> u32 {
		self.request_id += 1;
		self.request_id
	}

	fn poll(&mut self) -> io::Result<Option<Message>> {
		match self.reader.read(&mut self.connection)? {
			ReadResult::Message(m) => Ok(Some(m)),
			ReadResult::Idle => Ok(None),
			ReadResult::Closed => Err(io::ErrorKind::UnexpectedEof.into()),
		}
	}
}

struct Application {
	session_id: String,
	transport_id: String,
}

struct Player {
	link: Link,
	app: Application,
	items: Arc<Vec<QueueItem>>,
	index_of_url: HashMap<String, usize>,
	status: Arc<Mutex<Status>>,
	/// Songs `window_start..queued_end` are in the device's queue.
	window_start: usize,
	queued_end: usize,
	current: usize,
	media_session_id: Option<i64>,
	/// Set once a failing song has been skipped, so that one bad song cannot loop forever.
	skipped_after_error: Option<usize>,
}

impl Player {
	fn update(&self, change: impl FnOnce(&mut Status)) {
		let mut status = self.status.lock().unwrap();
		change(&mut status);
	}

	fn send_media(&mut self, payload: &Value) -> io::Result<()> {
		let destination = self.app.transport_id.clone();
		self.link.send(&destination, proto::NS_MEDIA, payload)
	}

	fn send_receiver(&mut self, payload: &Value) -> io::Result<()> {
		self.link
			.send(proto::PLATFORM_RECEIVER, proto::NS_RECEIVER, payload)
	}

	/// Replaces the device's queue by the songs from `index` on.
	fn load_from(&mut self, index: usize, start_time: f64) -> io::Result<()> {
		let end = (index + WINDOW).min(self.items.len());
		let id = self.link.next_id();
		let payload = proto::queue_load_payload(
			id,
			&self.app.session_id,
			&self.items[index..end],
			0,
			start_time,
		);
		self.send_media(&payload)?;
		self.window_start = index;
		self.queued_end = end;
		self.current = index;
		self.media_session_id = None;
		self.update(|s| {
			s.state = PlayerState::Loading;
			s.index = index;
			s.position = start_time;
			s.updated = Instant::now();
			s.duration = None;
		});
		Ok(())
	}

	fn top_up(&mut self) -> io::Result<()> {
		let total = self.items.len();
		if self.queued_end >= total || self.queued_end.saturating_sub(self.current) > TOP_UP_AT {
			return Ok(());
		}
		let Some(media_session_id) = self.media_session_id else {
			return Ok(());
		};
		let end = (self.queued_end + WINDOW).min(total);
		let id = self.link.next_id();
		let payload =
			proto::queue_insert_payload(id, media_session_id, &self.items[self.queued_end..end]);
		self.send_media(&payload)?;
		self.queued_end = end;
		Ok(())
	}

	fn jump(&mut self, offset: i64) -> io::Result<()> {
		let Some(target) = self.current.checked_add_signed(offset as isize) else {
			return Ok(());
		};
		if target >= self.items.len() {
			return Ok(());
		}
		match self.media_session_id {
			Some(media_session_id) if (self.window_start..self.queued_end).contains(&target) => {
				let id = self.link.next_id();
				let payload = serde_json::json!({
					"type": "QUEUE_UPDATE",
					"requestId": id,
					"mediaSessionId": media_session_id,
					"jump": offset,
				});
				self.send_media(&payload)
			}
			_ => self.load_from(target, 0.0),
		}
	}

	fn apply(&mut self, command: Command) -> io::Result<Option<End>> {
		let media_session_id = self.media_session_id;
		match command {
			Command::Play | Command::Pause | Command::Seek(_) => {
				let Some(media_session_id) = media_session_id else {
					return Ok(None);
				};
				let id = self.link.next_id();
				let payload = match command {
					Command::Play => proto::media_command_payload("PLAY", id, media_session_id),
					Command::Pause => proto::media_command_payload("PAUSE", id, media_session_id),
					Command::Seek(seconds) => proto::seek_payload(id, media_session_id, seconds),
					_ => unreachable!(),
				};
				self.send_media(&payload)?;
			}
			Command::Next => self.jump(1)?,
			Command::Previous => {
				if self.current == 0 {
					return self.apply(Command::Seek(0.0));
				}
				self.jump(-1)?;
			}
			Command::Jump(index) => {
				if index < self.items.len() {
					self.load_from(index, 0.0)?;
				}
			}
			Command::Volume(level) => {
				let id = self.link.next_id();
				self.send_receiver(&proto::set_volume_payload(id, Some(level), None))?;
			}
			Command::Mute(muted) => {
				let id = self.link.next_id();
				self.send_receiver(&proto::set_volume_payload(id, None, Some(muted)))?;
			}
			Command::Stop => return Ok(Some(End::Stopped)),
		}
		Ok(None)
	}

	fn on_media_status(&mut self, status: &Value) -> io::Result<Option<End>> {
		let Some(entry) = status.get("status").and_then(|s| s.get(0)) else {
			return Ok(None);
		};

		if let Some(id) = entry.get("mediaSessionId").and_then(Value::as_i64) {
			self.media_session_id = Some(id);
		}

		let media = entry.get("media");
		if let Some(index) = media
			.and_then(|m| m.get("contentId"))
			.and_then(Value::as_str)
			.and_then(|url| self.index_of_url.get(url))
		{
			self.current = *index;
		}
		let duration = media
			.and_then(|m| m.get("duration"))
			.and_then(Value::as_f64);
		let position = entry.get("currentTime").and_then(Value::as_f64);
		let idle_reason = entry.get("idleReason").and_then(Value::as_str);

		let state = match entry.get("playerState").and_then(Value::as_str) {
			Some("PLAYING") => PlayerState::Playing,
			Some("PAUSED") => PlayerState::Paused,
			Some("BUFFERING") => PlayerState::Buffering,
			Some("IDLE") => PlayerState::Idle,
			_ => return Ok(None),
		};

		// While a new queue is loading, the old queue's last status is not news.
		if state == PlayerState::Idle && idle_reason == Some("INTERRUPTED") {
			return Ok(None);
		}

		let current = self.current;
		self.update(|s| {
			s.state = state;
			s.index = current;
			if let Some(position) = position {
				s.position = position;
				s.updated = Instant::now();
			}
			if duration.is_some() {
				s.duration = duration;
			}
			if state != PlayerState::Idle {
				s.error = None;
			}
		});

		if state == PlayerState::Idle {
			let next = self.current + 1;
			match idle_reason {
				Some("FINISHED") if self.queued_end < self.items.len() => {
					self.load_from(self.queued_end, 0.0)?;
				}
				Some("FINISHED") => return Ok(Some(End::Finished)),
				Some("ERROR") => {
					self.update(|s| {
						s.error = Some("The device could not play this song".to_owned());
					});
					if self.skipped_after_error != Some(self.current) && next < self.items.len() {
						self.skipped_after_error = Some(self.current);
						self.load_from(next, 0.0)?;
					}
				}
				_ => (),
			}
			return Ok(None);
		}

		self.top_up()?;
		Ok(None)
	}

	fn on_receiver_status(&mut self, status: &Value) -> Option<String> {
		let status = status.get("status")?;
		if let Some(volume) = status.get("volume") {
			let level = volume.get("level").and_then(Value::as_f64);
			let muted = volume.get("muted").and_then(Value::as_bool);
			self.update(|s| {
				if let Some(level) = level {
					s.volume = level;
				}
				if let Some(muted) = muted {
					s.muted = muted;
				}
			});
		}

		// Someone else (another phone, the TV remote) may have started another app.
		let apps = status.get("applications").and_then(Value::as_array);
		let ours = apps.is_some_and(|apps| {
			apps.iter()
				.any(|a| a.get("sessionId").and_then(Value::as_str) == Some(&self.app.session_id))
		});
		(!ours).then(|| "Another app took over the device".to_owned())
	}

	fn handle(&mut self, message: Message) -> io::Result<Option<Result<End, String>>> {
		let Some(payload) = message.json() else {
			return Ok(None);
		};
		let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");

		match (message.namespace.as_str(), kind) {
			(proto::NS_HEARTBEAT, "PING") => {
				self.link
					.send(&message.source, proto::NS_HEARTBEAT, &proto::pong_payload())?;
			}
			(proto::NS_CONNECTION, "CLOSE") => {
				return Ok(Some(Err("The device closed the connection".to_owned())));
			}
			(proto::NS_RECEIVER, "RECEIVER_STATUS") => {
				if let Some(reason) = self.on_receiver_status(&payload) {
					return Ok(Some(Err(reason)));
				}
			}
			(proto::NS_MEDIA, "MEDIA_STATUS") => {
				if let Some(end) = self.on_media_status(&payload)? {
					return Ok(Some(Ok(end)));
				}
			}
			(proto::NS_MEDIA, "LOAD_FAILED" | "INVALID_REQUEST" | "INVALID_PLAYER_STATE") => {
				warn!("Cast device refused a request: {payload}");
				self.update(|s| {
					s.error = Some("The device refused to play this song".to_owned());
				});
			}
			_ => debug!("Cast message ignored: {} {kind}", message.namespace),
		}
		Ok(None)
	}
}

fn wait_for_app(link: &mut Link) -> Result<Application, String> {
	let started = Instant::now();
	while started.elapsed() < LAUNCH_TIMEOUT {
		let message = link
			.poll()
			.map_err(|e| format!("Lost the connection while starting the player: {e}"))?;
		let Some(message) = message else { continue };

		if message.namespace == proto::NS_HEARTBEAT && message.kind().as_deref() == Some("PING") {
			link.send(&message.source, proto::NS_HEARTBEAT, &proto::pong_payload())
				.map_err(|e| e.to_string())?;
			continue;
		}
		if message.namespace != proto::NS_RECEIVER {
			continue;
		}
		let Some(payload) = message.json() else {
			continue;
		};
		match payload.get("type").and_then(Value::as_str) {
			Some("LAUNCH_ERROR") => {
				return Err("The device would not start its media player".to_owned())
			}
			Some("RECEIVER_STATUS") => (),
			_ => continue,
		}

		let apps = payload
			.get("status")
			.and_then(|s| s.get("applications"))
			.and_then(Value::as_array);
		for app in apps.into_iter().flatten() {
			let id = |key| app.get(key).and_then(Value::as_str).map(str::to_owned);
			if id("appId").as_deref() == Some(proto::DEFAULT_MEDIA_RECEIVER) {
				if let (Some(session_id), Some(transport_id)) = (id("sessionId"), id("transportId"))
				{
					return Ok(Application {
						session_id,
						transport_id,
					});
				}
			}
		}
	}
	Err("The device did not start its media player in time".to_owned())
}

pub fn run(params: Params) -> Result<End, String> {
	let Params {
		address,
		secure,
		items,
		start_index,
		start_time,
		status,
		commands,
	} = params;

	let connection = Connection::open(address, secure)
		.map_err(|e| format!("Could not connect to the device at {address}: {e}"))?;
	connection
		.set_read_timeout(TICK)
		.map_err(|e| e.to_string())?;

	let mut link = Link {
		connection,
		reader: Reader::default(),
		sender: format!("sender-polaris-{:08x}", rand::random::<u32>()),
		request_id: 0,
	};
	let io_error = |e: io::Error| format!("Lost the connection to the device: {e}");

	link.send(
		proto::PLATFORM_RECEIVER,
		proto::NS_CONNECTION,
		&proto::connect_payload(),
	)
	.map_err(io_error)?;
	let id = link.next_id();
	link.send(
		proto::PLATFORM_RECEIVER,
		proto::NS_RECEIVER,
		&proto::launch_payload(id, proto::DEFAULT_MEDIA_RECEIVER),
	)
	.map_err(io_error)?;

	let app = wait_for_app(&mut link)?;
	link.send(
		&app.transport_id,
		proto::NS_CONNECTION,
		&proto::connect_payload(),
	)
	.map_err(io_error)?;

	let index_of_url = items
		.iter()
		.enumerate()
		.map(|(i, item)| (item.url.clone(), i))
		.collect();

	let mut player = Player {
		link,
		app,
		items,
		index_of_url,
		status,
		window_start: 0,
		queued_end: 0,
		current: start_index,
		media_session_id: None,
		skipped_after_error: None,
	};
	player
		.load_from(start_index, start_time)
		.map_err(io_error)?;

	let mut last_heard = Instant::now();
	let mut last_heartbeat = Instant::now();
	let mut last_poll = Instant::now();

	let outcome = loop {
		// Commands
		let command = match player.commands_next(&commands) {
			Ok(c) => c,
			Err(()) => break Ok(End::Stopped),
		};
		if let Some(command) = command {
			match player.apply(command) {
				Ok(Some(end)) => break Ok(end),
				Ok(None) => (),
				Err(e) => break Err(io_error(e)),
			}
			continue;
		}

		// Messages from the device
		match player.link.poll() {
			Ok(Some(message)) => {
				last_heard = Instant::now();
				match player.handle(message) {
					Ok(Some(done)) => break done,
					Ok(None) => (),
					Err(e) => break Err(io_error(e)),
				}
				continue;
			}
			Ok(None) => (),
			Err(e) => break Err(io_error(e)),
		}

		// Keeping the connection alive, and the position fresh
		if last_heard.elapsed() > SILENCE_LIMIT {
			break Err("Lost contact with the device".to_owned());
		}
		if last_heartbeat.elapsed() > HEARTBEAT_EVERY {
			last_heartbeat = Instant::now();
			let sent = player.link.send(
				proto::PLATFORM_RECEIVER,
				proto::NS_HEARTBEAT,
				&proto::ping_payload(),
			);
			if let Err(e) = sent {
				break Err(io_error(e));
			}
		}
		if last_poll.elapsed() > STATUS_POLL_EVERY {
			last_poll = Instant::now();
			let id = player.link.next_id();
			if let Err(e) = player.send_media(&proto::get_status_payload(id)) {
				break Err(io_error(e));
			}
		}
	};

	// Leave the device as we found it. Failing to say goodbye is not worth reporting.
	let id = player.link.next_id();
	let _ = player.send_receiver(&proto::stop_payload(id, &player.app.session_id));
	let transport = player.app.transport_id.clone();
	let _ = player
		.link
		.send(&transport, proto::NS_CONNECTION, &proto::close_payload());

	outcome
}

impl Player {
	/// Waits a tick for a command. `Err` means that nobody can send commands anymore.
	fn commands_next(&self, commands: &Receiver<Command>) -> Result<Option<Command>, ()> {
		match commands.try_recv() {
			Ok(c) => Ok(Some(c)),
			Err(TryRecvError::Empty) => Ok(None),
			Err(TryRecvError::Disconnected) => Err(()),
		}
	}
}
