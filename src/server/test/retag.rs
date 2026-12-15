use std::path::{Path, PathBuf};

use http::StatusCode;
use id3::{Encoding, Frame, TagLike, Version};

use crate::server::dto;
use crate::server::test::constants::*;
use crate::server::test::{protocol, ServiceType, TestService};
use crate::test_name;

/// "ปลายทาง" and "ท่านผู้ชม" as Windows-874 bytes, read back as Latin-1.
const BAD_TITLE: &str = "\u{bb}\u{c5}\u{d2}\u{c2}\u{b7}\u{d2}\u{a7}";
const GOOD_TITLE: &str = "ปลายทาง";
const BAD_ALBUM: &str = "\u{b7}\u{e8}\u{d2}\u{b9}\u{bc}\u{d9}\u{e9}\u{aa}\u{c1}";
const GOOD_ALBUM: &str = "ท่านผู้ชม";

const THAI: Option<dto::LegacyEncoding> = Some(dto::LegacyEncoding::Thai);
const JAPANESE: Option<dto::LegacyEncoding> = Some(dto::LegacyEncoding::Japanese);

const UTF8_TITLE: &str = "Café del Mar";
const SJIS_TITLE: &str = "ピクニック";

const BROKEN: &str = "broken.mp3";
const BROKEN_UTF8: &str = "broken-utf8.mp3";
const BROKEN_SJIS: &str = "broken-sjis.mp3";
const HEALTHY: &str = "healthy.mp3";
const FLAC: &str = "song.flac";

/// A service whose only mount is a scratch folder with:
/// - `broken.mp3`: ID3v2.3, title and album are mislabelled Windows-874 written as Latin-1
/// - `healthy.mp3`: ID3v2.3 with a proper Unicode Thai title
/// - `broken-utf8.mp3`: title saved as UTF-8 but labelled as Latin-1
/// - `broken-sjis.mp3`: title saved as Shift_JIS but labelled as Latin-1
/// - `song.flac`: not an ID3 file
async fn service_with_broken_tags(test_name: &str) -> (ServiceType, PathBuf) {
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
	for name in [BROKEN, HEALTHY, BROKEN_UTF8, BROKEN_SJIS] {
		std::fs::copy(&source, music_dir.join(name)).unwrap();
	}

	for (name, title, encoding) in [
		(BROKEN_UTF8, UTF8_TITLE, encoding_rs::UTF_8),
		(BROKEN_SJIS, SJIS_TITLE, encoding_rs::SHIFT_JIS),
	] {
		let (bytes, _, _) = encoding.encode(title);
		let garbled: String = bytes.iter().map(|b| *b as char).collect();
		let mut tag = id3::Tag::read_from_path(music_dir.join(name)).unwrap();
		tag.add_frame(Frame::text("TIT2", garbled).set_encoding(Some(Encoding::Latin1)));
		tag.write_to_path(music_dir.join(name), Version::Id3v23)
			.unwrap();
	}

	let mut tag = id3::Tag::read_from_path(music_dir.join(BROKEN)).unwrap();
	tag.add_frame(Frame::text("TIT2", BAD_TITLE).set_encoding(Some(Encoding::Latin1)));
	tag.add_frame(Frame::text("TALB", BAD_ALBUM).set_encoding(Some(Encoding::Latin1)));
	tag.write_to_path(music_dir.join(BROKEN), Version::Id3v23)
		.unwrap();

	let mut tag = id3::Tag::read_from_path(music_dir.join(HEALTHY)).unwrap();
	tag.set_title(GOOD_TITLE);
	tag.write_to_path(music_dir.join(HEALTHY), Version::Id3v23)
		.unwrap();

	let flac: PathBuf = [
		TEST_MOUNT_SOURCE,
		"Khemmis",
		"Hunted",
		"01 - Above The Water.mp3",
	]
	.iter()
	.collect();
	std::fs::copy(flac, music_dir.join(FLAC)).unwrap();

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

fn song(name: &str) -> PathBuf {
	Path::new(TEST_MOUNT_NAME).join(name)
}

/// The bytes after the ID3v2 tag: the audio, which a retag must never change.
fn audio_bytes(bytes: &[u8]) -> Vec<u8> {
	assert_eq!(&bytes[0..3], b"ID3");
	let size = bytes[6..10]
		.iter()
		.fold(0usize, |acc, b| (acc << 7) | (*b as usize & 0x7F));
	let footer = if bytes[5] & 0x10 != 0 { 10 } else { 0 };
	let mut audio = &bytes[10 + size + footer..];
	// Padding after the frames is part of the tag.
	while audio.first() == Some(&0) {
		audio = &audio[1..];
	}
	audio.to_vec()
}

async fn retag(
	service: &mut ServiceType,
	paths: Vec<PathBuf>,
	encoding: Option<dto::LegacyEncoding>,
	dry_run: bool,
) -> Vec<dto::RetagResult> {
	let response = service
		.fetch_json::<_, Vec<dto::RetagResult>>(&protocol::retag(paths, encoding, dry_run))
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	response.into_body()
}

#[tokio::test]
async fn retag_requires_admin() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let before = std::fs::read(music_dir.join(BROKEN)).unwrap();

	service.logout().await;
	let request = protocol::retag(vec![song(BROKEN)], THAI, false);
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::UNAUTHORIZED
	);

	service.login().await;
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::FORBIDDEN
	);

	assert_eq!(std::fs::read(music_dir.join(BROKEN)).unwrap(), before);
}

#[tokio::test]
async fn retag_dry_run_changes_nothing() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let before = std::fs::read(music_dir.join(BROKEN)).unwrap();

	let results = retag(&mut service, vec![song(BROKEN)], THAI, true).await;
	assert_eq!(results.len(), 1);
	assert_eq!(results[0].status, dto::RetagStatus::WouldFix);
	assert_eq!(results[0].backup_path, None);
	let proposed: Vec<_> = results[0]
		.fixes
		.iter()
		.map(|f| (f.field, f.proposed.as_str()))
		.collect();
	assert_eq!(
		proposed,
		vec![
			(dto::TagField::Title, GOOD_TITLE),
			(dto::TagField::Album, GOOD_ALBUM)
		]
	);

	assert_eq!(std::fs::read(music_dir.join(BROKEN)).unwrap(), before);
}

#[tokio::test]
async fn retag_defaults_to_dry_run() {
	let input: dto::RetagInput = serde_json::from_str(r#"{"files": []}"#).unwrap();
	assert!(input.dry_run);
}

#[tokio::test]
async fn retag_golden_path() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let path = music_dir.join(BROKEN);
	let original = std::fs::read(&path).unwrap();
	let original_tag = id3::Tag::read_from_path(&path).unwrap();

	let results = retag(&mut service, vec![song(BROKEN)], THAI, false).await;
	assert_eq!(
		results[0].status,
		dto::RetagStatus::Fixed,
		"{:?}",
		results[0].error
	);

	// The tag is fixed, still ID3v2.3, and every other frame is untouched.
	let tag = id3::Tag::read_from_path(&path).unwrap();
	assert_eq!(tag.version(), Version::Id3v23);
	assert_eq!(tag.title(), Some(GOOD_TITLE));
	assert_eq!(tag.album(), Some(GOOD_ALBUM));
	assert_eq!(tag.artist(), original_tag.artist());
	assert_eq!(tag.track(), original_tag.track());
	assert_eq!(tag.pictures().count(), original_tag.pictures().count());
	assert_eq!(tag.frames().count(), original_tag.frames().count());

	// The audio is byte for byte the same.
	assert_eq!(
		audio_bytes(&std::fs::read(&path).unwrap()),
		audio_bytes(&original)
	);

	// The original file was backed up as it was.
	let backup = results[0].backup_path.clone().unwrap();
	assert_eq!(std::fs::read(&backup).unwrap(), original);

	// No temporary file was left behind.
	let leftovers: Vec<_> = std::fs::read_dir(&music_dir)
		.unwrap()
		.filter_map(|e| e.ok())
		.filter(|e| e.file_name().to_string_lossy().contains("polaris-retag"))
		.collect();
	assert!(leftovers.is_empty());

	// The index picks up the new tags, and there is nothing left to repair.
	service.index().await;
	let response = service
		.fetch_json::<_, dto::GetSongsBulkOutput>(&protocol::songs(dto::GetSongsBulkInput {
			paths: vec![song(BROKEN)],
		}))
		.await;
	assert_eq!(response.body().songs[0].title.as_deref(), Some(GOOD_TITLE));
	let issues = service
		.fetch_json::<_, Vec<dto::TagIssue>>(&protocol::tag_issues(Some("encoding=thai")))
		.await;
	assert!(!issues.body().iter().any(|i| i.path == song(BROKEN)));

	// Running it again is harmless.
	let results = retag(&mut service, vec![song(BROKEN)], THAI, false).await;
	assert_eq!(results[0].status, dto::RetagStatus::NothingToFix);
}

#[tokio::test]
async fn retag_reports_each_file_separately() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let healthy_before = std::fs::read(music_dir.join(HEALTHY)).unwrap();

	let results = retag(
		&mut service,
		vec![
			song(HEALTHY),
			song(FLAC),
			song("missing.mp3"),
			PathBuf::from("not-a-mount/x.mp3"),
			song("../escape.mp3"),
			song(BROKEN),
		],
		THAI,
		false,
	)
	.await;
	let statuses: Vec<_> = results.iter().map(|r| r.status).collect();
	assert_eq!(
		statuses,
		vec![
			dto::RetagStatus::NothingToFix,
			dto::RetagStatus::Unsupported,
			dto::RetagStatus::Failed,
			dto::RetagStatus::Failed,
			dto::RetagStatus::Failed,
			dto::RetagStatus::Fixed,
		]
	);
	assert_eq!(
		std::fs::read(music_dir.join(HEALTHY)).unwrap(),
		healthy_before
	);
}

#[tokio::test]
async fn retag_limits_batch_size() {
	let (mut service, _) = service_with_broken_tags(&test_name!()).await;
	let paths = (0..1001).map(|i| song(&format!("{i}.mp3"))).collect();
	let request = protocol::retag(paths, THAI, true);
	assert_eq!(
		service.fetch(&request).await.status(),
		StatusCode::BAD_REQUEST
	);
}

#[tokio::test]
async fn legacy_codepages_are_only_repaired_when_chosen() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let before = std::fs::read(music_dir.join(BROKEN)).unwrap();

	let results = retag(
		&mut service,
		vec![song(BROKEN), song(BROKEN_SJIS)],
		None,
		false,
	)
	.await;
	let statuses: Vec<_> = results.iter().map(|r| r.status).collect();
	assert_eq!(
		statuses,
		vec![
			dto::RetagStatus::NothingToFix,
			dto::RetagStatus::NothingToFix
		]
	);

	// Choosing the wrong codepage does not touch the file either.
	let results = retag(&mut service, vec![song(BROKEN_SJIS)], THAI, false).await;
	assert_eq!(results[0].status, dto::RetagStatus::NothingToFix);

	assert_eq!(std::fs::read(music_dir.join(BROKEN)).unwrap(), before);
}

#[tokio::test]
async fn repairs_utf8_without_choosing_a_codepage() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let results = retag(&mut service, vec![song(BROKEN_UTF8)], None, false).await;
	assert_eq!(
		results[0].status,
		dto::RetagStatus::Fixed,
		"{:?}",
		results[0].error
	);
	assert_eq!(results[0].fixes[0].decoded_as, "UTF-8");
	let tag = id3::Tag::read_from_path(music_dir.join(BROKEN_UTF8)).unwrap();
	assert_eq!(tag.title(), Some(UTF8_TITLE));
}

#[tokio::test]
async fn repairs_japanese_when_chosen() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let results = retag(&mut service, vec![song(BROKEN_SJIS)], JAPANESE, false).await;
	assert_eq!(
		results[0].status,
		dto::RetagStatus::Fixed,
		"{:?}",
		results[0].error
	);
	assert_eq!(results[0].fixes[0].decoded_as, "Shift_JIS");
	let tag = id3::Tag::read_from_path(music_dir.join(BROKEN_SJIS)).unwrap();
	assert_eq!(tag.title(), Some(SJIS_TITLE));
}

#[tokio::test]
async fn tag_issues_depend_on_the_chosen_codepage() {
	let (mut service, _) = service_with_broken_tags(&test_name!()).await;
	service.index().await;
	let paths_for = |issues: &Vec<dto::TagIssue>| {
		let mut paths: Vec<_> = issues.iter().map(|i| i.path.clone()).collect();
		paths.sort();
		paths
	};

	let none = service
		.fetch_json::<_, Vec<dto::TagIssue>>(&protocol::tag_issues(None))
		.await;
	assert_eq!(paths_for(none.body()), vec![song(BROKEN_UTF8)]);

	let thai = service
		.fetch_json::<_, Vec<dto::TagIssue>>(&protocol::tag_issues(Some("encoding=thai")))
		.await;
	assert_eq!(
		paths_for(thai.body()),
		vec![song(BROKEN_UTF8), song(BROKEN)]
	);

	let japanese = service
		.fetch_json::<_, Vec<dto::TagIssue>>(&protocol::tag_issues(Some("encoding=japanese")))
		.await;
	assert_eq!(
		paths_for(japanese.body()),
		vec![song(BROKEN_SJIS), song(BROKEN_UTF8)]
	);

	let response = service
		.fetch(&protocol::tag_issues(Some("encoding=klingon")))
		.await;
	assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn tag_issues_auto_detects_codepages() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	// A Thai file whose name confirms the reading, next to the ones without a hint
	std::fs::copy(music_dir.join(BROKEN), music_dir.join("06 - ปลายทาง.mp3")).unwrap();
	service.index().await;

	let response = service
		.fetch_json::<_, Vec<dto::TagIssue>>(&protocol::tag_issues(Some("auto=true")))
		.await;
	assert_eq!(response.status(), StatusCode::OK);
	let issues = response.into_body();
	let issue = |name: &str| {
		issues
			.iter()
			.find(|i| i.path == song(name))
			.unwrap()
			.clone()
	};
	let suggested = |i: &dto::TagIssue| i.suggested.map(|s| i.candidates[s].clone());

	let confirmed = issue("06 - ปลายทาง.mp3");
	let chosen = suggested(&confirmed).unwrap();
	assert_eq!(chosen.encoding, THAI);
	assert_eq!(chosen.confidence, dto::TagIssueConfidence::High);
	assert_eq!(chosen.fixes[0].proposed, GOOD_TITLE);

	// Nothing in its name either, and Shift_JIS bytes are often valid GBK too: the admin
	// chooses, with the Japanese reading on offer.
	let sjis = issue(BROKEN_SJIS);
	let readings: Vec<_> = sjis
		.candidates
		.iter()
		.map(|c| (c.encoding, c.fixes[0].proposed.clone()))
		.collect();
	assert!(readings.contains(&(JAPANESE, SJIS_TITLE.to_owned())));
	assert_eq!(sjis.suggested, None);

	let utf8 = issue(BROKEN_UTF8);
	assert_eq!(utf8.candidates.len(), 1);
	assert_eq!(utf8.candidates[0].encoding, None);
	assert_eq!(utf8.suggested, Some(0));

	// Without a hint, the Thai reading is offered, but never as confident.
	let unconfirmed = issue(BROKEN);
	assert!(unconfirmed.candidates.iter().any(|c| c.encoding == THAI));
	assert!(unconfirmed
		.candidates
		.iter()
		.all(|c| c.confidence == dto::TagIssueConfidence::Medium));

	assert!(!issues.iter().any(|i| i.path == song(HEALTHY)));
}

#[tokio::test]
async fn retag_uses_a_codepage_per_file() {
	let (mut service, music_dir) = service_with_broken_tags(&test_name!()).await;
	let request = dto::RetagInput {
		files: vec![
			dto::RetagFile {
				path: song(BROKEN),
				encoding: THAI,
			},
			dto::RetagFile {
				path: song(BROKEN_SJIS),
				encoding: JAPANESE,
			},
			dto::RetagFile {
				path: song(BROKEN_UTF8),
				encoding: None,
			},
		],
		dry_run: false,
	};
	let response = service
		.fetch_json::<_, Vec<dto::RetagResult>>(
			&http::Request::builder()
				.method(http::Method::POST)
				.uri("/api/retag")
				.body(request)
				.unwrap(),
		)
		.await;
	let statuses: Vec<_> = response.body().iter().map(|r| r.status).collect();
	assert_eq!(statuses, vec![dto::RetagStatus::Fixed; 3]);

	let title = |name: &str| {
		id3::Tag::read_from_path(music_dir.join(name))
			.unwrap()
			.title()
			.map(str::to_owned)
	};
	assert_eq!(title(BROKEN).as_deref(), Some(GOOD_TITLE));
	assert_eq!(title(BROKEN_SJIS).as_deref(), Some(SJIS_TITLE));
	assert_eq!(title(BROKEN_UTF8).as_deref(), Some(UTF8_TITLE));
}
