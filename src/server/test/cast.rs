use http::{header, Method, Request, StatusCode};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::app::cast::fake::FakeDevice;
use crate::server::dto::{self, CastAction, CastControlInput, CastState};
use crate::server::test::{constants::*, protocol, ServiceType, TestService};
use crate::test_name;

fn song(name: &str) -> PathBuf {
	PathBuf::from_iter([TEST_MOUNT_NAME, "Khemmis", "Hunted", name])
}

fn control(action: CastAction) -> CastControlInput {
	CastControlInput {
		action,
		index: None,
		seconds: None,
		level: None,
		muted: None,
	}
}

/// A server with Chromecast turned on and a fake device configured, ready for a regular user.
async fn setup(test_name: &str, device: &FakeDevice) -> ServiceType {
	let config = format!(
		"chromecast_enabled = true\nchromecast_devices = [\"Kitchen={}\"]\n",
		device.address
	);
	let mut service = ServiceType::new_with_config(test_name, &config).await;
	service.complete_initial_setup().await;
	service.login_admin().await;
	service.index().await;
	service.login().await;
	service
}

async fn device_id(service: &mut ServiceType) -> String {
	let response = service
		.fetch_json::<_, Vec<dto::CastDevice>>(&protocol::cast_devices())
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	response.body()[0].id.clone()
}

async fn start(
	service: &mut ServiceType,
	device_id: &str,
	songs: Vec<PathBuf>,
) -> dto::StartCastOutput {
	let response = service
		.fetch_json::<_, dto::StartCastOutput>(&protocol::start_cast(dto::StartCastInput {
			device_id: device_id.to_owned(),
			paths: songs,
			index: None,
			position: None,
		}))
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	response.into_body()
}

async fn wait_for_state(
	service: &mut ServiceType,
	device_id: &str,
	state: CastState,
) -> dto::CastSession {
	let started = Instant::now();
	loop {
		let response = service
			.fetch_json::<_, dto::CastSession>(&protocol::cast_session(device_id))
			.await;
		assert_eq!(response.status(), StatusCode::OK);
		if response.body().state == state {
			return response.into_body();
		}
		assert!(
			started.elapsed() < Duration::from_secs(10),
			"still {:?}",
			response.body().state
		);
		tokio::time::sleep(Duration::from_millis(50)).await;
	}
}

fn get(uri: &str) -> Request<()> {
	Request::builder()
		.method(Method::GET)
		.uri(uri)
		.body(())
		.unwrap()
}

/// Path and query of the link the device was given for a song, as it would request it.
fn link_of(device: &FakeDevice, index: usize, kind: &str) -> String {
	let loads = device.received_of("QUEUE_LOAD");
	let item = &loads[0]["queueData"]["items"][index]["media"];
	let url = match kind {
		"audio" => item["contentId"].as_str().unwrap(),
		_ => item["metadata"]["images"][0]["url"].as_str().unwrap(),
	};
	let start = url.find("/cast/").unwrap();
	url[start..].to_owned()
}

#[tokio::test]
async fn cast_requires_auth() {
	let mut service = ServiceType::new(&test_name!()).await;
	for request in [
		protocol::cast_devices(),
		protocol::cast_sessions(),
		protocol::cast_session("x"),
	] {
		assert_eq!(
			service.fetch(&request).await.status(),
			StatusCode::UNAUTHORIZED
		);
	}
	assert_eq!(
		service.fetch(&protocol::stop_cast("x")).await.status(),
		StatusCode::UNAUTHORIZED
	);
}

#[tokio::test]
async fn cast_is_off_until_an_administrator_turns_it_on() {
	let mut service = ServiceType::new(&test_name!()).await;
	service.complete_initial_setup().await;
	service.login_admin().await;

	let settings = service
		.fetch_json::<_, dto::Settings>(&protocol::get_settings())
		.await;
	assert!(!settings.body().chromecast_enabled);
	for request in [
		protocol::cast_devices(),
		protocol::cast_sessions(),
		protocol::cast_session("x"),
	] {
		assert_eq!(
			service.fetch(&request).await.status(),
			StatusCode::NOT_FOUND
		);
	}

	let enable = protocol::put_settings(dto::NewSettings {
		chromecast_enabled: Some(true),
		..Default::default()
	});
	assert_eq!(service.fetch(&enable).await.status(), StatusCode::OK);
	let settings = service
		.fetch_json::<_, dto::Settings>(&protocol::get_settings())
		.await;
	assert!(settings.body().chromecast_enabled);
	let response = service.fetch(&protocol::cast_devices()).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(
		service.fetch(&protocol::cast_sessions()).await.status(),
		StatusCode::OK
	);

	// Regular users cannot change it
	service.login().await;
	let disable = protocol::put_settings(dto::NewSettings {
		chromecast_enabled: Some(false),
		..Default::default()
	});
	assert_eq!(
		service.fetch(&disable).await.status(),
		StatusCode::FORBIDDEN
	);
}

#[tokio::test]
async fn cast_golden_path() {
	let device = FakeDevice::start();
	let mut service = setup(&test_name!(), &device).await;

	let devices = service
		.fetch_json::<_, Vec<dto::CastDevice>>(&protocol::cast_devices())
		.await;
	assert_eq!(devices.body().len(), 1);
	assert_eq!(devices.body()[0].name, "Kitchen");
	assert_eq!(devices.body()[0].address, device.address.to_string());
	assert!(devices.body()[0].configured);
	let device_id = devices.body()[0].id.clone();

	// Starting answers right away
	let started = start(
		&mut service,
		&device_id,
		vec![
			song("01 - Above The Water.mp3"),
			song("02 - Candlelight.mp3"),
		],
	)
	.await;
	assert!(started.skipped.is_empty());
	assert_eq!(started.session.owner, TEST_USERNAME);
	assert_eq!(started.session.queue.len(), 2);

	let session = wait_for_state(&mut service, &device_id, CastState::Playing).await;
	assert_eq!(session.index, 0);
	assert_eq!(session.duration, Some(200.0));
	assert!(!session.ended);
	assert_eq!(session.error, None);

	let listed = service
		.fetch_json::<_, Vec<dto::CastSession>>(&protocol::cast_sessions())
		.await;
	assert_eq!(listed.body().len(), 1);
	assert_eq!(listed.body()[0].device.id, device_id);

	// Controls reach the device
	let mut pause = control(CastAction::Pause);
	let response = service
		.fetch(&protocol::control_cast(&device_id, pause.clone()))
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	wait_for_state(&mut service, &device_id, CastState::Paused).await;
	pause.action = CastAction::Play;
	service
		.fetch(&protocol::control_cast(&device_id, pause))
		.await;
	wait_for_state(&mut service, &device_id, CastState::Playing).await;

	let mut seek = control(CastAction::Seek);
	seek.seconds = Some(33.0);
	service
		.fetch(&protocol::control_cast(&device_id, seek))
		.await;
	device.wait_for_message("SEEK", 1);

	let mut volume = control(CastAction::Volume);
	volume.level = Some(0.3);
	service
		.fetch(&protocol::control_cast(&device_id, volume))
		.await;
	device.wait(|d| d.volume().0 == 0.3);

	let mut mute = control(CastAction::Mute);
	mute.muted = Some(true);
	service
		.fetch(&protocol::control_cast(&device_id, mute))
		.await;
	device.wait(|d| d.volume().1);

	service
		.fetch(&protocol::control_cast(
			&device_id,
			control(CastAction::Next),
		))
		.await;
	device.wait_for_message("QUEUE_UPDATE", 1);

	// Stopping ends it
	let response = service.fetch(&protocol::stop_cast(&device_id)).await;
	assert_eq!(response.status(), StatusCode::OK);
	device.wait_for_message("STOP", 1);
	assert_eq!(
		service
			.fetch(&protocol::cast_session(&device_id))
			.await
			.status(),
		StatusCode::NOT_FOUND
	);
	assert_eq!(
		service
			.fetch(&protocol::stop_cast(&device_id))
			.await
			.status(),
		StatusCode::NOT_FOUND
	);
}

#[tokio::test]
async fn the_device_fetches_songs_with_the_link_it_was_given() {
	let device = FakeDevice::start();
	let mut service = setup(&test_name!(), &device).await;
	let device_id = device_id(&mut service).await;
	start(
		&mut service,
		&device_id,
		vec![
			song("01 - Above The Water.mp3"),
			song("02 - Candlelight.mp3"),
		],
	)
	.await;
	device.wait_for_message("QUEUE_LOAD", 1);

	let audio = link_of(&device, 1, "audio");
	let art = link_of(&device, 1, "art");
	assert!(audio.starts_with("/cast/audio/1?t="));
	assert!(art.starts_with("/cast/art/1?t="));

	// A device has no account: the link is all it has
	service.logout().await;
	let response = service.fetch_bytes(&get(&audio)).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(
		response.headers().get(header::CONTENT_TYPE).unwrap(),
		"audio/mpeg"
	);
	assert_eq!(
		response
			.headers()
			.get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
			.unwrap(),
		"*"
	);
	assert_eq!(
		response.headers().get(header::ACCEPT_RANGES).unwrap(),
		"bytes"
	);
	assert_eq!(response.body().len(), 24_142);

	// It seeks with range requests
	let ranged = Request::builder()
		.method(Method::GET)
		.uri(&audio)
		.header(header::RANGE, "bytes=100-199")
		.body(())
		.unwrap();
	let response = service.fetch_bytes(&ranged).await;
	assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
	assert_eq!(response.body().len(), 100);
	assert_eq!(
		response.headers().get(header::CONTENT_RANGE).unwrap(),
		"bytes 100-199/24142"
	);

	let response = service.fetch_bytes(&get(&art)).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(
		response.headers().get(header::CONTENT_TYPE).unwrap(),
		"image/jpeg"
	);
	assert!(response.body().starts_with(&[0xff, 0xd8]));

	// Other songs, other tokens and no token do not work
	let token = audio.split("?t=").nth(1).unwrap();
	for bad in [
		format!("/cast/audio/2?t={token}"),
		format!("/cast/audio/1?t={}", "0".repeat(token.len())),
		format!("/cast/audio/1?t={}", &token[1..]),
		"/cast/audio/1".to_owned(),
		"/cast/audio/1?t=".to_owned(),
		format!("/cast/audio/-1?t={token}"),
		format!("/cast/art/5?t={token}"),
		format!("/cast/audio/abc?t={token}"),
	] {
		let status = service.fetch(&get(&bad)).await.status();
		assert!(
			status.is_client_error(),
			"{bad} answered {status}, expected a client error"
		);
	}
	assert_ne!(
		service.fetch(&get("/cast/audio/1?t=bogus")).await.status(),
		StatusCode::OK
	);

	// Once the cast is over the link is dead
	service.login().await;
	service.fetch(&protocol::stop_cast(&device_id)).await;
	service.logout().await;
	assert_eq!(
		service.fetch(&get(&audio)).await.status(),
		StatusCode::NOT_FOUND
	);
	assert_eq!(
		service.fetch(&get(&art)).await.status(),
		StatusCode::NOT_FOUND
	);
}

#[tokio::test]
async fn cast_leaves_out_songs_without_artwork_and_formats_devices_cannot_play() {
	let device = FakeDevice::start();
	let mut service = setup(&test_name!(), &device).await;
	let device_id = device_id(&mut service).await;

	let started = start(
		&mut service,
		&device_id,
		vec![
			song("01 - Above The Water.mp3"),
			PathBuf::from("collection/missing.mp3"),
		],
	)
	.await;
	assert_eq!(
		started.session.queue,
		vec![song("01 - Above The Water.mp3")]
	);
	assert_eq!(
		started.skipped,
		vec![dto::SkippedCastSong {
			path: PathBuf::from("collection/missing.mp3"),
			reason: "not found".to_owned(),
		}]
	);

	let nothing = service
		.fetch(&protocol::start_cast(dto::StartCastInput {
			device_id: device_id.clone(),
			paths: vec![PathBuf::from("collection/missing.mp3")],
			index: None,
			position: None,
		}))
		.await;
	assert_eq!(nothing.status(), StatusCode::BAD_REQUEST);

	let unknown = service
		.fetch(&protocol::start_cast(dto::StartCastInput {
			device_id: "nope".to_owned(),
			paths: vec![song("01 - Above The Water.mp3")],
			index: None,
			position: None,
		}))
		.await;
	assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

	let negative = service
		.fetch(&protocol::start_cast(dto::StartCastInput {
			device_id,
			paths: vec![song("01 - Above The Water.mp3")],
			index: None,
			position: Some(-1.0),
		}))
		.await;
	assert_eq!(negative.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn cast_checks_commands() {
	let device = FakeDevice::start();
	let mut service = setup(&test_name!(), &device).await;
	let device_id = device_id(&mut service).await;
	start(
		&mut service,
		&device_id,
		vec![song("01 - Above The Water.mp3")],
	)
	.await;
	wait_for_state(&mut service, &device_id, CastState::Playing).await;

	let with = |action: CastAction, f: &dyn Fn(&mut CastControlInput)| {
		let mut input = control(action);
		f(&mut input);
		protocol::control_cast(&device_id, input)
	};

	let bad = [
		with(CastAction::Jump, &|_| ()),
		with(CastAction::Seek, &|_| ()),
		with(CastAction::Seek, &|i| i.seconds = Some(-5.0)),
		with(CastAction::Seek, &|i| i.seconds = Some(f64::NAN)),
		with(CastAction::Volume, &|_| ()),
		with(CastAction::Volume, &|i| i.level = Some(1.5)),
		with(CastAction::Volume, &|i| i.level = Some(-0.1)),
		with(CastAction::Mute, &|_| ()),
	];
	for request in bad {
		let status = service.fetch(&request).await.status();
		assert_eq!(status, StatusCode::BAD_REQUEST, "{:?}", request.body());
	}
	// Nothing reached the device
	tokio::time::sleep(Duration::from_millis(300)).await;
	assert!(device.received_of("SEEK").is_empty());
	assert_eq!(device.volume(), (1.0, false));

	let unknown_device = protocol::control_cast("nope", control(CastAction::Pause));
	assert_eq!(
		service.fetch(&unknown_device).await.status(),
		StatusCode::NOT_FOUND
	);

	service.fetch(&protocol::stop_cast(&device_id)).await;
}

#[tokio::test]
async fn cast_belongs_to_the_user_who_started_it() {
	let device = FakeDevice::start();
	let mut service = setup(&test_name!(), &device).await;
	let device_id = device_id(&mut service).await;
	start(
		&mut service,
		&device_id,
		vec![song("01 - Above The Water.mp3")],
	)
	.await;
	wait_for_state(&mut service, &device_id, CastState::Playing).await;

	// An administrator sees and controls everything
	service.login_admin().await;
	let listed = service
		.fetch_json::<_, Vec<dto::CastSession>>(&protocol::cast_sessions())
		.await;
	assert_eq!(listed.body().len(), 1);
	assert_eq!(listed.body()[0].owner, TEST_USERNAME);
	let response = service
		.fetch(&protocol::control_cast(
			&device_id,
			control(CastAction::Pause),
		))
		.await;
	assert_eq!(response.status(), StatusCode::OK);

	// Other users do not, and cannot take the device over
	let other = "someone_else";
	service
		.fetch(&protocol::create_user(dto::NewUser {
			name: other.to_owned(),
			password: "pw".to_owned(),
			admin: false,
		}))
		.await;
	service.login_internal(other, "pw").await;

	let listed = service
		.fetch_json::<_, Vec<dto::CastSession>>(&protocol::cast_sessions())
		.await;
	assert!(listed.body().is_empty());
	assert_eq!(
		service
			.fetch(&protocol::cast_session(&device_id))
			.await
			.status(),
		StatusCode::FORBIDDEN
	);
	assert_eq!(
		service
			.fetch(&protocol::control_cast(
				&device_id,
				control(CastAction::Pause)
			))
			.await
			.status(),
		StatusCode::FORBIDDEN
	);
	assert_eq!(
		service
			.fetch(&protocol::stop_cast(&device_id))
			.await
			.status(),
		StatusCode::FORBIDDEN
	);
	let takeover = service
		.fetch(&protocol::start_cast(dto::StartCastInput {
			device_id: device_id.clone(),
			paths: vec![song("02 - Candlelight.mp3")],
			index: None,
			position: None,
		}))
		.await;
	assert_eq!(takeover.status(), StatusCode::CONFLICT);

	// The owner still can
	service.login().await;
	assert_eq!(
		service
			.fetch(&protocol::stop_cast(&device_id))
			.await
			.status(),
		StatusCode::OK
	);
}
