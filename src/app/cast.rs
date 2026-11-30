//! Playing music on Chromecast devices, started from the server.
//!
//! The server finds devices on the network, connects to the one chosen by the user, and tells it
//! to play a queue of songs by fetching them from this server. A web page or app only needs to
//! ask for this, and can be closed afterwards.
//!
//! The device cannot send credentials, so each cast session has its own random token, put in the
//! stream links. It only gives access to the songs of that session, and stops working when the
//! session is over.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use log::{error, info, warn};
use rand::rngs::SysRng;
use rand::TryRng;

use crate::app::{config, index, Error};

mod discovery;
#[cfg(test)]
pub mod fake;
mod protocol;
mod session;
mod transport;

use protocol::QueueItem;

/// The most songs a single cast can hold.
const MAX_QUEUE_LENGTH: usize = 2000;
/// How long the outcome of a session stays visible after it ended.
const ENDED_SESSION_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Device {
	pub id: String,
	pub name: String,
	pub model: Option<String>,
	pub address: SocketAddr,
	/// Whether the device comes from the configuration file, not from discovery.
	pub configured: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayerState {
	Connecting,
	Loading,
	Buffering,
	Playing,
	Paused,
	Idle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
	Play,
	Pause,
	Next,
	Previous,
	Jump(usize),
	Seek(f64),
	Volume(f64),
	Mute(bool),
	Stop,
}

#[derive(Clone, Debug)]
pub struct Status {
	pub state: PlayerState,
	pub index: usize,
	/// Seconds into the song, as of `updated`.
	pub position: f64,
	pub updated: Instant,
	pub duration: Option<f64>,
	pub volume: f64,
	pub muted: bool,
	pub error: Option<String>,
	/// The session is over: nothing is playing anymore.
	pub ended: bool,
}

impl Status {
	fn new(index: usize, start_time: f64) -> Self {
		Self {
			state: PlayerState::Connecting,
			index,
			position: start_time,
			updated: Instant::now(),
			duration: None,
			volume: 1.0,
			muted: false,
			error: None,
			ended: false,
		}
	}
}

#[derive(Clone, Debug)]
pub struct CastSong {
	pub real_path: PathBuf,
	/// Where to find an image for this song, as a real path.
	pub artwork_path: Option<PathBuf>,
	pub content_type: &'static str,
}

#[derive(Clone, Debug)]
pub struct SessionInfo {
	pub device: Device,
	pub owner: String,
	pub status: Status,
	pub queue: Vec<PathBuf>,
}

impl SessionInfo {
	/// Where the device is in the current song right now.
	pub fn current_position(&self) -> f64 {
		let mut position = self.status.position;
		if self.status.state == PlayerState::Playing && !self.status.ended {
			position += self.status.updated.elapsed().as_secs_f64();
		}
		match self.status.duration {
			Some(duration) => position.min(duration),
			None => position,
		}
	}
}

pub struct Started {
	pub session: SessionInfo,
	/// Songs that were left out, with the reason.
	pub skipped: Vec<(PathBuf, &'static str)>,
}

struct Session {
	id: u64,
	owner: String,
	device: Device,
	token: String,
	songs: Arc<Vec<CastSong>>,
	queue: Vec<PathBuf>,
	commands: Sender<Command>,
	status: Arc<Mutex<Status>>,
	ended_at: Option<Instant>,
}

#[derive(Default)]
struct Inner {
	discovery: Option<discovery::Discovery>,
	sessions: HashMap<String, Session>,
	next_session_id: u64,
}

#[derive(Clone)]
pub struct Manager {
	config_manager: config::Manager,
	index_manager: index::Manager,
	port: u16,
	secure: bool,
	discover: bool,
	inner: Arc<Mutex<Inner>>,
}

impl Manager {
	pub fn new(config_manager: config::Manager, index_manager: index::Manager, port: u16) -> Self {
		Self {
			config_manager,
			index_manager,
			port,
			// Tests talk to a stand-in for a device, which does not do TLS.
			secure: !cfg!(test),
			// Nor do tests look for devices on the network of whoever runs them.
			discover: !cfg!(test),
			inner: Default::default(),
		}
	}

	async fn ensure_enabled(&self) -> Result<(), Error> {
		if self.config_manager.get_chromecast_enabled().await {
			Ok(())
		} else {
			// Stop looking for devices as soon as the feature is turned off.
			self.inner.lock().unwrap().discovery = None;
			Err(Error::CastDisabled)
		}
	}

	/// The devices that can be played on. Looking for them starts the first time this is called,
	/// so devices may be missing from the first answer.
	pub async fn devices(&self) -> Result<Vec<Device>, Error> {
		self.ensure_enabled().await?;

		let mut devices =
			parse_configured_devices(&self.config_manager.get_chromecast_devices().await);

		let mut inner = self.inner.lock().unwrap();
		if self.discover && inner.discovery.is_none() {
			match discovery::Discovery::start() {
				Ok(d) => inner.discovery = Some(d),
				Err(e) => error!("Could not start looking for Chromecast devices: {e}"),
			}
		}
		if let Some(discovery) = &inner.discovery {
			for found in discovery.devices() {
				if !devices.iter().any(|d| d.address.ip() == found.address.ip()) {
					devices.push(found);
				}
			}
		}
		drop(inner);

		devices.sort_by_key(|d| d.name.to_lowercase());
		Ok(devices)
	}

	/// Starts playing `paths` on a device, from the song at `index`, replacing what the device
	/// was playing.
	pub async fn start(
		&self,
		user: &str,
		is_admin: bool,
		device_id: &str,
		paths: Vec<PathBuf>,
		index: usize,
		position: f64,
	) -> Result<Started, Error> {
		let device = self
			.devices()
			.await?
			.into_iter()
			.find(|d| d.id == device_id)
			.ok_or(Error::CastDeviceNotFound)?;

		if paths.len() > MAX_QUEUE_LENGTH {
			return Err(Error::CastQueueTooLong(MAX_QUEUE_LENGTH));
		}

		{
			let mut inner = self.inner.lock().unwrap();
			prune(&mut inner);
			if let Some(existing) = inner.sessions.get(device_id) {
				let in_use = existing.ended_at.is_none();
				if in_use && existing.owner != user && !is_admin {
					return Err(Error::CastDeviceBusy(existing.owner.clone()));
				}
			}
		}

		// Work out what can be played
		let found = self.index_manager.get_songs(paths.clone()).await;
		let mut songs = Vec::new();
		let mut queue = Vec::new();
		let mut items_info = Vec::new();
		let mut skipped = Vec::new();
		let mut start_in_queue = None;

		for (position_in_request, (path, song)) in paths.into_iter().zip(found).enumerate() {
			if position_in_request >= index && start_in_queue.is_none() {
				start_in_queue = Some(songs.len());
			}
			let Ok(song) = song else {
				skipped.push((path, "not found"));
				continue;
			};
			let extension = song
				.virtual_path
				.extension()
				.and_then(|e| e.to_str())
				.map(str::to_lowercase)
				.unwrap_or_default();
			let Some(content_type) = content_type_for(&extension) else {
				skipped.push((path, "format not supported by Chromecast"));
				continue;
			};
			let artwork_path = match &song.artwork {
				Some(a) => self.config_manager.resolve_virtual_path(a).await.ok(),
				None => None,
			};
			songs.push(CastSong {
				real_path: song.real_path.clone(),
				artwork_path,
				content_type,
			});
			queue.push(song.virtual_path.clone());
			items_info.push(song);
		}

		if songs.is_empty() {
			return Err(Error::CastNothingToPlay);
		}
		let start_index = start_in_queue.unwrap_or(0).min(songs.len() - 1);

		// Where the device can reach us
		let base_url = match self.config_manager.get_chromecast_base_url().await {
			Some(url) => url.trim_end_matches('/').to_owned(),
			None => {
				let Some(ip) = local_address_towards(device.address) else {
					return Err(Error::CastServerUnreachable);
				};
				format!("http://{}", SocketAddr::new(ip, self.port))
			}
		};

		let token = random_token()?;
		let items: Vec<QueueItem> = items_info
			.iter()
			.zip(songs.iter())
			.enumerate()
			.map(|(i, (song, cast_song))| QueueItem {
				url: format!("{base_url}/cast/audio/{i}?t={token}"),
				content_type: cast_song.content_type.to_owned(),
				duration: song.duration.map(|d| d as f64),
				title: song.title.clone().or_else(|| {
					song.virtual_path
						.file_stem()
						.map(|s| s.to_string_lossy().into_owned())
				}),
				artist: (!song.artists.is_empty()).then(|| song.artists.join(", ")),
				album: song.album.clone(),
				image_url: cast_song
					.artwork_path
					.is_some()
					.then(|| format!("{base_url}/cast/art/{i}?t={token}")),
			})
			.collect();

		let status = Arc::new(Mutex::new(Status::new(start_index, position)));
		let (commands, command_receiver) = channel();

		// Replace the previous session of this device, if any
		let session_id = {
			let mut inner = self.inner.lock().unwrap();
			if let Some(previous) = inner.sessions.remove(device_id) {
				let _ = previous.commands.send(Command::Stop);
			}
			inner.next_session_id += 1;
			let session_id = inner.next_session_id;
			inner.sessions.insert(
				device_id.to_owned(),
				Session {
					id: session_id,
					owner: user.to_owned(),
					device: device.clone(),
					token,
					songs: Arc::new(songs),
					queue,
					commands,
					status: status.clone(),
					ended_at: None,
				},
			);
			session_id
		};

		let params = session::Params {
			address: device.address,
			secure: self.secure,
			items: Arc::new(items),
			start_index,
			start_time: position.max(0.0),
			status: status.clone(),
			commands: command_receiver,
		};

		info!("Casting to {} ({}) for {user}", device.name, device.address);
		let manager = self.clone();
		let device_key = device_id.to_owned();
		let thread = std::thread::Builder::new()
			.name(format!("cast-{device_id}"))
			.spawn(move || {
				let outcome = session::run(params);
				manager.finish(&device_key, session_id, &status, outcome);
			});
		if let Err(e) = thread {
			error!("Could not start a Chromecast session: {e}");
			self.inner.lock().unwrap().sessions.remove(device_id);
			return Err(Error::CastDeviceUnavailable(
				"could not start a session".to_owned(),
			));
		}

		let session = self.session(user, is_admin, device_id)?;
		Ok(Started { session, skipped })
	}

	fn finish(
		&self,
		device_id: &str,
		session_id: u64,
		status: &Arc<Mutex<Status>>,
		outcome: Result<session::End, String>,
	) {
		match &outcome {
			Ok(end) => info!("Cast to {device_id} is over: {end:?}"),
			Err(e) => warn!("Cast to {device_id} failed: {e}"),
		}

		{
			let mut status = status.lock().unwrap();
			status.ended = true;
			status.state = PlayerState::Idle;
			if let Err(e) = outcome {
				status.error = Some(e);
			}
		}

		let mut inner = self.inner.lock().unwrap();
		if let Some(session) = inner.sessions.get_mut(device_id) {
			if session.id == session_id {
				session.ended_at = Some(Instant::now());
			}
		}
	}

	fn authorized<'a>(
		inner: &'a mut Inner,
		user: &str,
		is_admin: bool,
		device_id: &str,
	) -> Result<&'a mut Session, Error> {
		prune(inner);
		let session = inner
			.sessions
			.get_mut(device_id)
			.ok_or(Error::CastSessionNotFound)?;
		if session.owner != user && !is_admin {
			return Err(Error::CastPermissionDenied);
		}
		Ok(session)
	}

	fn describe(session: &Session) -> SessionInfo {
		SessionInfo {
			device: session.device.clone(),
			owner: session.owner.clone(),
			status: session.status.lock().unwrap().clone(),
			queue: session.queue.clone(),
		}
	}

	pub fn session(
		&self,
		user: &str,
		is_admin: bool,
		device_id: &str,
	) -> Result<SessionInfo, Error> {
		let mut inner = self.inner.lock().unwrap();
		Ok(Self::describe(Self::authorized(
			&mut inner, user, is_admin, device_id,
		)?))
	}

	/// The sessions the user may see: their own, or all of them for administrators.
	pub fn sessions(&self, user: &str, is_admin: bool) -> Vec<SessionInfo> {
		let mut inner = self.inner.lock().unwrap();
		prune(&mut inner);
		let mut sessions: Vec<_> = inner
			.sessions
			.values()
			.filter(|s| is_admin || s.owner == user)
			.map(Self::describe)
			.collect();
		sessions.sort_by(|a, b| a.device.name.cmp(&b.device.name));
		sessions
	}

	pub fn control(
		&self,
		user: &str,
		is_admin: bool,
		device_id: &str,
		command: Command,
	) -> Result<(), Error> {
		let mut inner = self.inner.lock().unwrap();
		let session = Self::authorized(&mut inner, user, is_admin, device_id)?;
		if session.ended_at.is_some() {
			return Err(Error::CastSessionNotFound);
		}
		session
			.commands
			.send(command)
			.map_err(|_| Error::CastSessionNotFound)
	}

	/// Stops playing and forgets the session.
	pub fn stop(&self, user: &str, is_admin: bool, device_id: &str) -> Result<(), Error> {
		let mut inner = self.inner.lock().unwrap();
		let session = Self::authorized(&mut inner, user, is_admin, device_id)?;
		let _ = session.commands.send(Command::Stop);
		inner.sessions.remove(device_id);
		Ok(())
	}

	/// The song at `index` of the session that owns `token`, if that session is still going.
	pub fn song_for_token(&self, token: &str, index: usize) -> Option<CastSong> {
		let inner = self.inner.lock().unwrap();
		let session = inner.sessions.values().find(|s| {
			s.ended_at.is_none() && constant_time_eq(s.token.as_bytes(), token.as_bytes())
		})?;
		session.songs.get(index).cloned()
	}
}

fn prune(inner: &mut Inner) {
	inner
		.sessions
		.retain(|_, s| s.ended_at.is_none_or(|t| t.elapsed() < ENDED_SESSION_TTL));
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
	a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random_token() -> Result<String, Error> {
	let mut bytes = [0u8; 16];
	SysRng
		.try_fill_bytes(&mut bytes)
		.map_err(|_| Error::EntropyUnavailable)?;
	Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The address of this machine on the network that leads to `target`. Nothing is sent: connecting
/// a UDP socket only makes the system pick a route.
fn local_address_towards(target: SocketAddr) -> Option<IpAddr> {
	let bind = if target.is_ipv4() {
		"0.0.0.0:0"
	} else {
		"[::]:0"
	};
	let socket = UdpSocket::bind(bind).ok()?;
	socket.connect(target).ok()?;
	let ip = socket.local_addr().ok()?.ip();
	(!ip.is_unspecified()).then_some(ip)
}

/// Content types Chromecast devices can play, by file extension.
pub fn content_type_for(extension: &str) -> Option<&'static str> {
	match extension {
		"mp3" => Some("audio/mpeg"),
		"m4a" | "m4b" => Some("audio/mp4"),
		"flac" => Some("audio/flac"),
		"ogg" | "opus" => Some("audio/ogg"),
		"wav" => Some("audio/wav"),
		"webm" => Some("audio/webm"),
		_ => None,
	}
}

/// Reads `address`, `address:port` or `name=address[:port]` entries of the configuration.
fn parse_configured_devices(entries: &[String]) -> Vec<Device> {
	const DEFAULT_PORT: u16 = 8009;

	entries
		.iter()
		.filter_map(|entry| {
			let (name, address) = match entry.split_once('=') {
				Some((name, address)) => (Some(name.trim()), address.trim()),
				None => (None, entry.trim()),
			};
			let address = address.parse::<SocketAddr>().ok().or_else(|| {
				address
					.parse::<IpAddr>()
					.ok()
					.map(|ip| SocketAddr::new(ip, DEFAULT_PORT))
			});
			let Some(address) = address else {
				warn!("Ignoring Chromecast device `{entry}`: it is not an IP address");
				return None;
			};
			Some(Device {
				id: format!("configured-{}-{}", address.ip(), address.port()),
				name: name
					.filter(|n| !n.is_empty())
					.map(str::to_owned)
					.unwrap_or_else(|| address.ip().to_string()),
				model: None,
				address,
				configured: true,
			})
		})
		.collect()
}

#[cfg(test)]
mod test;
