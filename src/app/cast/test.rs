use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::json;

use super::fake::{FakeDevice, APP_SESSION, TRANSPORT};
use super::protocol::{self as proto, QueueItem};
use super::session::{self, End};
use super::*;
use crate::app::test::ContextBuilder;
use crate::test_name;

fn items(count: usize) -> Arc<Vec<QueueItem>> {
	Arc::new(
		(0..count)
			.map(|i| QueueItem {
				url: format!("http://polaris.test/cast/audio/{i}?t=token"),
				content_type: "audio/mpeg".to_owned(),
				duration: Some(200.0),
				title: Some(format!("Song {i}")),
				artist: Some("Artist".to_owned()),
				album: None,
				image_url: None,
			})
			.collect(),
	)
}

struct Running {
	status: Arc<Mutex<Status>>,
	commands: Sender<Command>,
	thread: JoinHandle<Result<End, String>>,
}

fn run_session(device: &FakeDevice, items: Arc<Vec<QueueItem>>, start_index: usize) -> Running {
	let status = Arc::new(Mutex::new(Status::new(start_index, 0.0)));
	let (commands, receiver) = channel();
	let params = session::Params {
		address: device.address,
		secure: false,
		items,
		start_index,
		start_time: 0.0,
		status: status.clone(),
		commands: receiver,
	};
	let thread = std::thread::spawn(move || session::run(params));
	Running {
		status,
		commands,
		thread,
	}
}

impl Running {
	fn wait_for(&self, condition: impl Fn(&Status) -> bool) {
		let started = Instant::now();
		while !condition(&self.status.lock().unwrap()) {
			assert!(
				started.elapsed() < Duration::from_secs(10),
				"timed out, status is {:?}",
				self.status.lock().unwrap()
			);
			std::thread::sleep(Duration::from_millis(20));
		}
	}

	fn finish(self) -> Result<End, String> {
		self.thread.join().unwrap()
	}
}

fn url(i: usize) -> String {
	format!("http://polaris.test/cast/audio/{i}?t=token")
}

#[test]
fn starts_the_media_player_and_loads_the_first_songs() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(25), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	// The player is asked for, and joined
	let launches = device.received_of("LAUNCH");
	assert_eq!(launches.len(), 1);
	assert_eq!(launches[0]["appId"], proto::DEFAULT_MEDIA_RECEIVER);
	let connections: Vec<_> = device
		.received()
		.into_iter()
		.filter(|m| m.namespace == proto::NS_CONNECTION)
		.map(|m| m.destination)
		.collect();
	assert_eq!(connections, vec!["receiver-0", TRANSPORT]);

	// Only the first songs are sent, devices only take small messages
	let loads = device.received_of("QUEUE_LOAD");
	assert_eq!(loads.len(), 1);
	assert_eq!(loads[0]["sessionId"], APP_SESSION);
	let items_sent = loads[0]["queueData"]["items"].as_array().unwrap();
	assert_eq!(items_sent.len(), 10);
	let first = &items_sent[0]["media"];
	assert_eq!(first["contentId"], url(0));
	assert_eq!(first["contentType"], "audio/mpeg");
	assert_eq!(first["metadata"]["title"], "Song 0");
	assert_eq!(first["metadata"]["artist"], "Artist");

	running.commands.send(Command::Stop).unwrap();
	assert_eq!(running.finish(), Ok(End::Stopped));
	assert_eq!(device.wait_for_message("STOP", 1).len(), 1);
}

#[test]
fn reports_what_the_device_plays() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(5), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.send_media_status(&url(2), "PAUSED", None, 31.5);
	running.wait_for(|s| s.state == PlayerState::Paused);
	let status = running.status.lock().unwrap().clone();
	assert_eq!(status.index, 2);
	assert_eq!(status.position, 31.5);
	assert_eq!(status.duration, Some(200.0));
	drop(status);

	device.send(
		proto::NS_RECEIVER,
		json!({ "type": "RECEIVER_STATUS", "status": {
			"applications": [{ "appId": proto::DEFAULT_MEDIA_RECEIVER, "sessionId": APP_SESSION, "transportId": TRANSPORT }],
			"volume": { "level": 0.25, "muted": true },
		}}),
	);
	running.wait_for(|s| s.muted);
	assert_eq!(running.status.lock().unwrap().volume, 0.25);

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn starts_from_the_requested_song() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(30), 12);
	running.wait_for(|s| s.state == PlayerState::Playing);
	assert_eq!(running.status.lock().unwrap().index, 12);

	let load = &device.received_of("QUEUE_LOAD")[0];
	assert_eq!(load["queueData"]["items"][0]["media"]["contentId"], url(12));
	assert_eq!(device.queue().len(), 10);

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn adds_songs_to_the_device_queue_as_it_plays() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(25), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);
	assert!(device.received_of("QUEUE_INSERT").is_empty());

	// Far from the end of what the device holds: nothing to add
	device.send_media_status(&url(3), "PLAYING", None, 1.0);
	running.wait_for(|s| s.index == 3);
	std::thread::sleep(Duration::from_millis(300));
	assert!(device.received_of("QUEUE_INSERT").is_empty());

	// Close to the end of it: the next ones are added
	device.send_media_status(&url(7), "PLAYING", None, 1.0);
	let inserts = device.wait_for_message("QUEUE_INSERT", 1);
	let added = inserts[0]["items"].as_array().unwrap();
	assert_eq!(added.len(), 10);
	assert_eq!(added[0]["media"]["contentId"], url(10));
	assert_eq!(inserts[0]["mediaSessionId"], 1);
	assert_eq!(device.queue().len(), 20);

	// And again, until the end of the queue
	device.send_media_status(&url(17), "PLAYING", None, 1.0);
	let inserts = device.wait_for_message("QUEUE_INSERT", 2);
	assert_eq!(inserts[1]["items"].as_array().unwrap().len(), 5);
	assert_eq!(inserts[1]["items"][0]["media"]["contentId"], url(20));
	assert_eq!(device.queue().len(), 25);

	device.send_media_status(&url(22), "PLAYING", None, 1.0);
	std::thread::sleep(Duration::from_millis(300));
	assert_eq!(device.received_of("QUEUE_INSERT").len(), 2);

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn ends_when_the_last_song_is_over() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(3), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.send_media_status(&url(2), "IDLE", Some("FINISHED"), 200.0);
	assert_eq!(running.finish(), Ok(End::Finished));
	assert_eq!(device.wait_for_message("STOP", 1).len(), 1);
}

#[test]
fn keeps_going_when_the_device_runs_out_of_the_songs_it_was_given() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(15), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	// The device finished its 10 songs without us having topped it up
	device.send_media_status(&url(9), "IDLE", Some("FINISHED"), 200.0);
	let loads = device.wait_for_message("QUEUE_LOAD", 2);
	assert_eq!(
		loads[1]["queueData"]["items"][0]["media"]["contentId"],
		url(10)
	);
	assert_eq!(loads[1]["queueData"]["items"].as_array().unwrap().len(), 5);
	running.wait_for(|s| s.index == 10);

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn skips_a_song_the_device_cannot_play() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(5), 1);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.send_media_status(&url(1), "IDLE", Some("ERROR"), 0.0);
	let loads = device.wait_for_message("QUEUE_LOAD", 2);
	assert_eq!(
		loads[1]["queueData"]["items"][0]["media"]["contentId"],
		url(2)
	);
	running.wait_for(|s| s.index == 2 && s.state == PlayerState::Playing);
	assert_eq!(running.status.lock().unwrap().error, None);

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn gives_up_on_a_song_that_fails_twice_in_a_row_without_looping() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(2), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.send_media_status(&url(0), "IDLE", Some("ERROR"), 0.0);
	device.wait_for_message("QUEUE_LOAD", 2);
	// The error is reported again for the same song: no endless reloading
	device.send_media_status(&url(0), "IDLE", Some("ERROR"), 0.0);
	std::thread::sleep(Duration::from_millis(400));
	assert_eq!(device.received_of("QUEUE_LOAD").len(), 2);
	assert!(running.status.lock().unwrap().error.is_some());

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn controls_playback() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(25), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	running.commands.send(Command::Pause).unwrap();
	running.wait_for(|s| s.state == PlayerState::Paused);
	assert_eq!(device.received_of("PAUSE")[0]["mediaSessionId"], 1);

	running.commands.send(Command::Play).unwrap();
	running.wait_for(|s| s.state == PlayerState::Playing);

	running.commands.send(Command::Seek(42.5)).unwrap();
	running.wait_for(|s| s.position == 42.5);
	assert_eq!(device.received_of("SEEK")[0]["currentTime"], 42.5);

	running.commands.send(Command::Volume(0.4)).unwrap();
	running.commands.send(Command::Mute(true)).unwrap();
	running.wait_for(|s| s.muted && s.volume == 0.4);
	assert_eq!(device.volume(), (0.4, true));

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn moves_between_songs() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(25), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	// Within what the device holds, it changes song itself
	running.commands.send(Command::Next).unwrap();
	let updates = device.wait_for_message("QUEUE_UPDATE", 1);
	assert_eq!(updates[0]["jump"], 1);
	device.send_media_status(&url(1), "PLAYING", None, 0.0);
	running.wait_for(|s| s.index == 1);

	running.commands.send(Command::Previous).unwrap();
	let updates = device.wait_for_message("QUEUE_UPDATE", 2);
	assert_eq!(updates[1]["jump"], -1);
	device.send_media_status(&url(0), "PLAYING", None, 0.0);
	running.wait_for(|s| s.index == 0);

	// Before the first song, it starts over
	running.commands.send(Command::Previous).unwrap();
	device.wait_for_message("SEEK", 1);
	assert_eq!(device.received_of("SEEK")[0]["currentTime"], 0.0);

	// Outside of what it holds, the queue is loaded again from there
	running.commands.send(Command::Jump(20)).unwrap();
	let loads = device.wait_for_message("QUEUE_LOAD", 2);
	assert_eq!(
		loads[1]["queueData"]["items"][0]["media"]["contentId"],
		url(20)
	);
	assert_eq!(loads[1]["queueData"]["items"].as_array().unwrap().len(), 5);
	running.wait_for(|s| s.index == 20);

	// Going back past the start of what it holds loads the queue again too
	running.commands.send(Command::Previous).unwrap();
	let loads = device.wait_for_message("QUEUE_LOAD", 3);
	assert_eq!(
		loads[2]["queueData"]["items"][0]["media"]["contentId"],
		url(19)
	);

	// There is nothing after the last song
	running.commands.send(Command::Jump(24)).unwrap();
	device.wait_for_message("QUEUE_LOAD", 4);
	running.commands.send(Command::Next).unwrap();
	running.commands.send(Command::Jump(99)).unwrap();
	std::thread::sleep(Duration::from_millis(400));
	assert_eq!(device.received_of("QUEUE_LOAD").len(), 4);
	assert_eq!(device.received_of("QUEUE_UPDATE").len(), 2);

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn answers_the_devices_heartbeat() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(2), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.send(proto::NS_HEARTBEAT, json!({ "type": "PING" }));
	device.wait(|d| {
		d.received()
			.iter()
			.any(|m| m.namespace == proto::NS_HEARTBEAT && m.payload.contains("PONG"))
	});

	running.commands.send(Command::Stop).unwrap();
	running.finish().unwrap();
}

#[test]
fn reports_a_device_that_hangs_up() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(2), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.hang_up();
	let error = running.finish().unwrap_err();
	assert!(error.contains("connection"), "{error}");
}

#[test]
fn reports_another_app_taking_over_the_device() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(2), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);

	device.send(
		proto::NS_RECEIVER,
		json!({ "type": "RECEIVER_STATUS", "status": { "applications": [
			{ "appId": "OTHER", "sessionId": "other-session", "transportId": "other" }
		]}}),
	);
	assert_eq!(
		running.finish().unwrap_err(),
		"Another app took over the device"
	);
}

#[test]
fn stops_when_nobody_can_send_commands_anymore() {
	let device = FakeDevice::start();
	let running = run_session(&device, items(2), 0);
	running.wait_for(|s| s.state == PlayerState::Playing);
	let Running {
		commands, thread, ..
	} = running;
	drop(commands);
	assert_eq!(thread.join().unwrap(), Ok(End::Stopped));
}

#[test]
fn reports_a_device_that_cannot_be_reached() {
	let address = {
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		listener.local_addr().unwrap()
	};
	let (_commands, receiver) = channel();
	let error = session::run(session::Params {
		address,
		secure: false,
		items: items(1),
		start_index: 0,
		start_time: 0.0,
		status: Arc::new(Mutex::new(Status::new(0, 0.0))),
		commands: receiver,
	})
	.unwrap_err();
	assert!(error.contains("Could not connect"), "{error}");
}

#[test]
fn reports_a_device_whose_player_never_starts() {
	let device = FakeDevice::start();
	device.ignore_launch();
	let running = run_session(&device, items(1), 0);
	device.wait_for_message("LAUNCH", 1);
	// Waiting out the whole timeout would slow the tests down: hang up instead
	device.hang_up();
	assert!(running.finish().is_err());
}

// Manager

mod manager {
	use super::*;

	const MOUNT: &str = "collection";

	async fn manager_for(
		test_name: String,
		devices: Vec<String>,
		enabled: bool,
	) -> (Manager, crate::app::test::Context) {
		let mut builder = ContextBuilder::new(test_name)
			.user("alice", "pw", false)
			.user("bob", "pw", false)
			.user("root", "pw", true)
			.mount(MOUNT, "test-data/small-collection")
			.mount("formats", "test-data/formats");
		builder.chromecast(enabled, &devices, None);
		let ctx = builder.build().await;
		ctx.scanner.run_scan().await.unwrap();
		let manager = Manager::new(ctx.config_manager.clone(), ctx.index_manager.clone(), 5050);
		(manager, ctx)
	}

	fn hunted(n: usize) -> PathBuf {
		let names = [
			"01 - Above The Water.mp3",
			"02 - Candlelight.mp3",
			"03 - Three Gates.mp3",
			"04 - Beyond The Door.mp3",
			"05 - Hunted.mp3",
		];
		PathBuf::from_iter([MOUNT, "Khemmis", "Hunted", names[n]])
	}

	fn path_and_token(url: &str) -> (String, String) {
		let (path, query) = url
			.split_once("/cast/")
			.unwrap()
			.1
			.split_once("?t=")
			.unwrap();
		(path.to_owned(), query.to_owned())
	}

	#[tokio::test]
	async fn is_off_by_default() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			false,
		)
		.await;
		assert!(matches!(manager.devices().await, Err(Error::CastDisabled)));
		let started = manager
			.start("alice", false, "any", vec![hunted(0)], 0, 0.0)
			.await;
		assert!(matches!(started, Err(Error::CastDisabled)));
	}

	#[tokio::test]
	async fn lists_the_configured_devices() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![
				format!("Kitchen={}", device.address),
				"192.168.1.20".to_owned(),
				"Den=192.168.1.21:9000".to_owned(),
				"not an address".to_owned(),
			],
			true,
		)
		.await;

		let devices = manager.devices().await.unwrap();
		let find = |name: &str| devices.iter().find(|d| d.name == name).unwrap();
		assert_eq!(find("Kitchen").address, device.address);
		assert_eq!(find("192.168.1.20").address.port(), 8009);
		assert_eq!(find("Den").address.to_string(), "192.168.1.21:9000");
		assert!(devices.iter().filter(|d| d.configured).count() >= 3);
		assert!(!devices.iter().any(|d| d.name == "not an address"));
	}

	#[tokio::test]
	async fn plays_songs_with_links_only_this_session_can_use() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		let started = manager
			.start(
				"alice",
				false,
				&device_id,
				vec![hunted(0), hunted(1), hunted(2)],
				1,
				12.0,
			)
			.await
			.unwrap();
		assert!(started.skipped.is_empty());
		assert_eq!(started.session.queue.len(), 3);
		assert_eq!(started.session.owner, "alice");

		let loads = device.wait_for_message("QUEUE_LOAD", 1);
		assert_eq!(loads[0]["currentTime"], 12.0);
		let sent = loads[0]["queueData"]["items"].as_array().unwrap();
		// The device is given the songs from the one to start with
		assert_eq!(sent.len(), 2);

		// Links point at this server, and do not carry any user credential
		let first = sent[0]["media"]["contentId"].as_str().unwrap();
		assert!(
			first.starts_with("http://127.0.0.1:5050/cast/audio/1?t="),
			"{first}"
		);
		assert!(!first.contains("alice") && !first.contains("auth_token"));
		assert_eq!(sent[0]["media"]["contentType"], "audio/mpeg");
		assert_eq!(sent[0]["media"]["metadata"]["title"], "Candlelight");
		assert_eq!(sent[1]["media"]["metadata"]["title"], "Three Gates");
		assert_eq!(sent[1]["media"]["metadata"]["artist"], "Khemmis");
		let art = sent[1]["media"]["metadata"]["images"][0]["url"]
			.as_str()
			.unwrap();
		assert!(art.contains("/cast/art/2?t="), "{art}");

		// The token opens those songs, and nothing else
		let (path, token) = path_and_token(first);
		assert_eq!(path, "audio/1");
		let song = manager.song_for_token(&token, 2).unwrap();
		assert!(song.real_path.ends_with("03 - Three Gates.mp3"));
		assert_eq!(song.content_type, "audio/mpeg");
		assert!(manager.song_for_token(&token, 3).is_none());
		assert!(manager.song_for_token("0123456789abcdef", 0).is_none());
		assert!(manager.song_for_token("", 0).is_none());
		assert!(manager
			.song_for_token(&token[..token.len() - 1], 0)
			.is_none());

		// Stopping revokes the token
		manager.stop("alice", false, &device_id).unwrap();
		assert!(manager.song_for_token(&token, 0).is_none());
		assert!(matches!(
			manager.session("alice", false, &device_id),
			Err(Error::CastSessionNotFound)
		));
		device.wait_for_message("STOP", 1);
	}

	#[tokio::test]
	async fn leaves_out_what_a_cast_device_cannot_play() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		let paths = vec![
			PathBuf::from("formats/sample.ape"),
			PathBuf::from("formats/sample.flac"),
			PathBuf::from("formats/sample.mka"),
			PathBuf::from("formats/does-not-exist.mp3"),
			PathBuf::from("formats/sample.opus"),
			PathBuf::from("formats/sample.aif"),
		];
		// Asking to start at the ape file, which is left out: the next playable song is used
		let started = manager
			.start("alice", false, &device_id, paths, 0, 0.0)
			.await
			.unwrap();
		assert_eq!(
			started.session.queue,
			vec![
				PathBuf::from("formats/sample.flac"),
				PathBuf::from("formats/sample.opus"),
			]
		);
		let skipped: Vec<_> = started
			.skipped
			.iter()
			.map(|(p, r)| (p.to_string_lossy().into_owned(), *r))
			.collect();
		assert_eq!(skipped.len(), 4);
		assert!(skipped.contains(&(
			"formats/sample.ape".to_owned(),
			"format not supported by Cast devices"
		)));
		assert!(skipped.contains(&("formats/does-not-exist.mp3".to_owned(), "not found")));

		let loads = device.wait_for_message("QUEUE_LOAD", 1);
		let types: Vec<_> = loads[0]["queueData"]["items"]
			.as_array()
			.unwrap()
			.iter()
			.map(|i| i["media"]["contentType"].as_str().unwrap().to_owned())
			.collect();
		assert_eq!(types, vec!["audio/flac", "audio/ogg"]);

		let nothing = manager
			.start(
				"alice",
				false,
				&device_id,
				vec![PathBuf::from("formats/sample.ape")],
				0,
				0.0,
			)
			.await;
		assert!(matches!(nothing, Err(Error::CastNothingToPlay)));
		manager.stop("alice", false, &device_id).unwrap();
	}

	#[tokio::test]
	async fn refuses_unknown_devices_and_huge_queues() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		let unknown = manager
			.start("alice", false, "nope", vec![hunted(0)], 0, 0.0)
			.await;
		assert!(matches!(unknown, Err(Error::CastDeviceNotFound)));

		let huge = manager
			.start("alice", false, &device_id, vec![hunted(0); 2001], 0, 0.0)
			.await;
		assert!(matches!(huge, Err(Error::CastQueueTooLong(2000))));
	}

	#[tokio::test]
	async fn keeps_casts_apart_between_users() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		manager
			.start("alice", false, &device_id, vec![hunted(0)], 0, 0.0)
			.await
			.unwrap();
		device.wait_for_message("QUEUE_LOAD", 1);

		// Others cannot see, control, stop or take over
		assert!(manager.sessions("bob", false).is_empty());
		assert_eq!(manager.sessions("alice", false).len(), 1);
		assert_eq!(manager.sessions("root", true).len(), 1);
		assert!(matches!(
			manager.session("bob", false, &device_id),
			Err(Error::CastPermissionDenied)
		));
		assert!(matches!(
			manager.control("bob", false, &device_id, Command::Pause),
			Err(Error::CastPermissionDenied)
		));
		assert!(matches!(
			manager.stop("bob", false, &device_id),
			Err(Error::CastPermissionDenied)
		));
		let takeover = manager
			.start("bob", false, &device_id, vec![hunted(1)], 0, 0.0)
			.await;
		assert!(matches!(takeover, Err(Error::CastDeviceBusy(owner)) if owner == "alice"));

		// Administrators can
		manager
			.control("root", true, &device_id, Command::Pause)
			.unwrap();
		device.wait_for_message("PAUSE", 1);
		manager
			.start("root", true, &device_id, vec![hunted(1)], 0, 0.0)
			.await
			.unwrap();
		assert_eq!(
			manager.session("root", true, &device_id).unwrap().owner,
			"root"
		);
		manager.stop("root", true, &device_id).unwrap();
	}

	#[tokio::test]
	async fn a_new_cast_replaces_the_previous_one() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		manager
			.start("alice", false, &device_id, vec![hunted(0)], 0, 0.0)
			.await
			.unwrap();
		let first = device.wait_for_message("QUEUE_LOAD", 1)[0]["queueData"]["items"][0]["media"]
			["contentId"]
			.as_str()
			.unwrap()
			.to_owned();
		let (_, first_token) = path_and_token(&first);

		manager
			.start("alice", false, &device_id, vec![hunted(1)], 0, 0.0)
			.await
			.unwrap();
		device.wait(|d| d.received_of("QUEUE_LOAD").len() >= 2);

		assert!(manager.song_for_token(&first_token, 0).is_none());
		assert_eq!(manager.sessions("alice", false).len(), 1);
		manager.stop("alice", false, &device_id).unwrap();
	}

	#[tokio::test]
	async fn remembers_why_a_cast_ended() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		manager
			.start("alice", false, &device_id, vec![hunted(0)], 0, 0.0)
			.await
			.unwrap();
		device.wait_for_message("QUEUE_LOAD", 1);
		device.hang_up();

		let started = Instant::now();
		let session = loop {
			let session = manager.session("alice", false, &device_id).unwrap();
			if session.status.ended {
				break session;
			}
			assert!(started.elapsed() < Duration::from_secs(10));
			tokio::time::sleep(Duration::from_millis(50)).await;
		};
		assert_eq!(session.status.state, PlayerState::Idle);
		assert!(session.status.error.is_some());

		// Controls and links are dead, but it can be replaced right away
		assert!(manager
			.control("alice", false, &device_id, Command::Play)
			.is_err());
	}

	#[tokio::test]
	async fn follows_the_playing_position() {
		let device = FakeDevice::start();
		let (manager, _ctx) = manager_for(
			test_name!(),
			vec![format!("Kitchen={}", device.address)],
			true,
		)
		.await;
		let device_id = manager.devices().await.unwrap()[0].id.clone();

		manager
			.start("alice", false, &device_id, vec![hunted(0)], 0, 10.0)
			.await
			.unwrap();
		let started = Instant::now();
		let session = loop {
			let session = manager.session("alice", false, &device_id).unwrap();
			if session.status.state == PlayerState::Playing {
				break session;
			}
			assert!(started.elapsed() < Duration::from_secs(10));
			tokio::time::sleep(Duration::from_millis(20)).await;
		};
		assert_eq!(session.status.position, 10.0);
		assert_eq!(session.status.duration, Some(200.0));
		tokio::time::sleep(Duration::from_millis(300)).await;
		let later = manager.session("alice", false, &device_id).unwrap();
		assert!(later.current_position() > 10.2 && later.current_position() < 12.0);
		manager.stop("alice", false, &device_id).unwrap();
	}
}

#[test]
fn only_formats_cast_devices_play_are_castable() {
	for supported in ["mp3", "m4a", "m4b", "flac", "ogg", "opus", "wav", "webm"] {
		assert!(content_type_for(supported).is_some(), "{supported}");
	}
	for unsupported in ["ape", "mpc", "aif", "aiff", "mka", ""] {
		assert!(content_type_for(unsupported).is_none(), "{unsupported}");
	}
}

#[test]
fn compares_tokens_without_stopping_at_the_first_difference() {
	assert!(constant_time_eq(b"abc", b"abc"));
	assert!(!constant_time_eq(b"abc", b"abd"));
	assert!(!constant_time_eq(b"abc", b"ab"));
	assert!(!constant_time_eq(b"", b"a"));
}

#[test]
fn work_out_an_address_for_a_device() {
	let loopback: SocketAddr = "127.0.0.1:8009".parse().unwrap();
	assert_eq!(
		local_address_towards(loopback),
		Some("127.0.0.1".parse().unwrap())
	);
}

mod tls {
	use std::io::Write;
	use std::net::TcpListener;
	use std::sync::Arc;

	use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
	use rustls::{ServerConfig, ServerConnection, StreamOwned};

	use super::*;
	use crate::app::cast::protocol::{Message, ReadResult, Reader};
	use crate::app::cast::transport::Connection;

	/// Devices present certificates nobody outside Google can vouch for, and which name another
	/// host than the address they are reached at.
	#[test]
	fn connects_to_devices_with_certificates_nobody_vouches_for() {
		let certified =
			rcgen::generate_simple_self_signed(vec!["not-the-device.example".to_owned()]).unwrap();
		let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
			certified.signing_key.serialize_der(),
		));
		let config = Arc::new(
			ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
				.with_safe_default_protocol_versions()
				.unwrap()
				.with_no_client_auth()
				.with_single_cert(vec![certified.cert.der().clone()], key)
				.unwrap(),
		);

		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let address = listener.local_addr().unwrap();
		let server = std::thread::spawn(move || {
			let (tcp, _) = listener.accept().unwrap();
			let mut stream = StreamOwned::new(ServerConnection::new(config).unwrap(), tcp);
			let mut reader = Reader::default();
			let ReadResult::Message(received) = reader.read(&mut stream).unwrap() else {
				panic!("expected a message");
			};
			let reply = Message::new(
				"receiver-0",
				"*",
				proto::NS_HEARTBEAT,
				&proto::pong_payload(),
			);
			stream.write_all(&proto::encode(&reply)).unwrap();
			stream.flush().unwrap();
			// Keep the connection open until the client has read the answer
			std::thread::sleep(Duration::from_millis(300));
			received
		});

		let mut connection = Connection::open(address, true).unwrap();
		connection.set_read_timeout(Duration::from_secs(5)).unwrap();
		let ping = Message::new(
			"sender-1",
			"receiver-0",
			proto::NS_HEARTBEAT,
			&proto::ping_payload(),
		);
		proto::write_message(&mut connection, &ping).unwrap();

		let mut reader = Reader::default();
		let ReadResult::Message(answer) = reader.read(&mut connection).unwrap() else {
			panic!("expected an answer");
		};
		assert_eq!(answer.kind().as_deref(), Some("PONG"));
		assert_eq!(server.join().unwrap(), ping);
	}

	#[test]
	fn refuses_a_server_that_does_not_speak_tls() {
		let listener = TcpListener::bind("127.0.0.1:0").unwrap();
		let address = listener.local_addr().unwrap();
		std::thread::spawn(move || {
			let (mut tcp, _) = listener.accept().unwrap();
			let _ = tcp.write_all(b"HTTP/1.1 200 OK\r\n\r\nthis is not TLS");
			std::thread::sleep(Duration::from_millis(300));
		});

		let mut connection = Connection::open(address, true).unwrap();
		connection.set_read_timeout(Duration::from_secs(5)).unwrap();
		let ping = Message::new("a", "b", proto::NS_HEARTBEAT, &proto::ping_payload());
		let outcome = proto::write_message(&mut connection, &ping)
			.and_then(|_| Reader::default().read(&mut connection).map(|_| ()));
		assert!(outcome.is_err());
	}
}
