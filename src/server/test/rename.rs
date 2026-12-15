use std::path::{Path, PathBuf};

use http::StatusCode;

use crate::server::dto;
use crate::server::test::constants::*;
use crate::server::test::protocol::V8;
use crate::server::test::{protocol, ServiceType, TestService};
use crate::test_name;

const SONG: &str = "song.mp3";
const OTHER_SONG: &str = "other.mp3";

/// Sets up a service whose only mount is a scratch copy of two songs, so that tests can
/// rename files without touching `test-data`.
async fn service_with_scratch_music(test_name: &str) -> (ServiceType, PathBuf) {
	let mut service = ServiceType::new(test_name).await;
	let music_dir: PathBuf = ["test-output", test_name, "music"].iter().collect();
	std::fs::create_dir_all(&music_dir).unwrap();
	let source: PathBuf = [
		TEST_MOUNT_SOURCE,
		"Khemmis",
		"Hunted",
		"02 - Candlelight.mp3",
	]
	.iter()
	.collect();
	for name in [SONG, OTHER_SONG] {
		std::fs::copy(&source, music_dir.join(name)).unwrap();
	}

	let mounts = vec![dto::MountDir {
		name: TEST_MOUNT_NAME.into(),
		source: std::fs::canonicalize(&music_dir).unwrap(),
	}];
	assert_eq!(
		service
			.fetch(&protocol::put_mount_dirs(mounts))
			.await
			.status(),
		StatusCode::OK
	);
	for (name, password, admin) in [
		(TEST_USERNAME_ADMIN, TEST_PASSWORD_ADMIN, true),
		(TEST_USERNAME, TEST_PASSWORD, false),
	] {
		let user = dto::NewUser {
			name: name.into(),
			password: password.into(),
			admin,
		};
		assert_eq!(
			service.fetch(&protocol::create_user(user)).await.status(),
			StatusCode::OK
		);
		if admin {
			service.login_admin().await;
		}
	}
	(service, music_dir)
}

fn virtual_song(name: &str) -> PathBuf {
	Path::new(TEST_MOUNT_NAME).join(name)
}

#[tokio::test]
async fn rename_requires_auth() {
	let (mut service, music_dir) = service_with_scratch_music(&test_name!()).await;
	service.logout().await;
	let request = protocol::rename_file(&virtual_song(SONG), "new.mp3");
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::UNAUTHORIZED
	);
	assert!(music_dir.join(SONG).exists());
}

#[tokio::test]
async fn rename_requires_admin() {
	let (mut service, music_dir) = service_with_scratch_music(&test_name!()).await;
	service.logout().await;
	service.login().await;
	let request = protocol::rename_file(&virtual_song(SONG), "new.mp3");
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::FORBIDDEN
	);
	assert!(music_dir.join(SONG).exists());
	assert!(!music_dir.join("new.mp3").exists());
}

#[tokio::test]
async fn rename_golden_path_updates_file_and_playlists() {
	let (mut service, music_dir) = service_with_scratch_music(&test_name!()).await;
	service.index().await;

	let playlist = dto::SavePlaylistInput {
		tracks: vec![virtual_song(SONG), virtual_song(OTHER_SONG)],
	};
	let response = service
		.fetch(&protocol::save_playlist(TEST_PLAYLIST_NAME, playlist))
		.await;
	assert_eq!(response.status(), StatusCode::OK);

	let request = protocol::rename_file(&virtual_song(SONG), "renamed.mp3");
	let response = service
		.fetch_json::<_, dto::RenameFileOutput>(&request)
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(response.body().path, virtual_song("renamed.mp3"));

	assert!(!music_dir.join(SONG).exists());
	assert!(music_dir.join("renamed.mp3").exists());

	let request = protocol::read_playlist::<V8>(TEST_PLAYLIST_NAME);
	let response = service.fetch_json::<_, dto::Playlist>(&request).await;
	assert_eq!(response.status(), StatusCode::OK);
	assert_eq!(
		response.body().songs.paths,
		vec![virtual_song("renamed.mp3"), virtual_song(OTHER_SONG)]
	);
}

#[tokio::test]
async fn rename_rejects_invalid_names() {
	let (mut service, music_dir) = service_with_scratch_music(&test_name!()).await;
	for bad_name in ["", "  ", ".", "..", "a/b.mp3", "..\\x.mp3", "../escape.mp3"] {
		let request = protocol::rename_file(&virtual_song(SONG), bad_name);
		assert_eq!(
			service.fetch(&request).await.status(),
			StatusCode::BAD_REQUEST,
			"name {bad_name:?}"
		);
	}
	assert!(music_dir.join(SONG).exists());
}

#[tokio::test]
async fn rename_refuses_to_overwrite() {
	let (mut service, music_dir) = service_with_scratch_music(&test_name!()).await;
	let request = protocol::rename_file(&virtual_song(SONG), OTHER_SONG);
	assert_eq!(service.fetch(&request).await.status(), StatusCode::CONFLICT);
	assert!(music_dir.join(SONG).exists());
	assert!(music_dir.join(OTHER_SONG).exists());
}

#[tokio::test]
async fn rename_missing_file_and_mount_root() {
	let (mut service, _music_dir) = service_with_scratch_music(&test_name!()).await;
	let request = protocol::rename_file(&virtual_song("nope.mp3"), "x.mp3");
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::NOT_FOUND
	);
	let request = protocol::rename_file(Path::new(TEST_MOUNT_NAME), "x");
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::BAD_REQUEST
	);
}

#[tokio::test]
async fn tag_issues_requires_admin() {
	let mut service = ServiceType::new(&test_name!()).await;
	service.complete_initial_setup().await;
	assert_eq!(
		service.fetch(&protocol::tag_issues(None)).await.status(),
		StatusCode::UNAUTHORIZED
	);
	service.login().await;
	assert_eq!(
		service.fetch(&protocol::tag_issues(None)).await.status(),
		StatusCode::FORBIDDEN
	);
}

#[tokio::test]
async fn tag_issues_is_empty_for_healthy_library() {
	let mut service = ServiceType::new(&test_name!()).await;
	service.complete_initial_setup().await;
	service.login_admin().await;
	service.index().await;
	let response = service
		.fetch_json::<_, Vec<dto::TagIssue>>(&protocol::tag_issues(None))
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	assert!(response.body().is_empty());
}
