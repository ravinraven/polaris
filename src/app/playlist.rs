use core::clone::Clone;
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use icu_collator::{
	options::{CollatorOptions, Strength},
	preferences::CollationNumericOrdering,
	Collator, CollatorPreferences,
};
use native_db::*;
use native_model::{native_model, Model};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use zip::{write::FileOptions, ZipArchive, ZipWriter};

use crate::app::{config, index, ndb, Error};

#[derive(Clone)]
pub struct Manager {
	config_manager: config::Manager,
	index_manager: index::Manager,
	db: ndb::Manager,
}

#[derive(Debug)]
pub struct PlaylistHeader {
	pub name: String,
	pub duration: Duration,
	pub num_songs_by_genre: HashMap<String, u32>,
}

#[derive(Debug)]
pub struct Playlist {
	pub header: PlaylistHeader,
	pub songs: Vec<PathBuf>,
}

#[derive(Debug, Default, PartialEq)]
struct M3UPlaylist {
	title: Option<String>,
	songs: Vec<PathBuf>,
}

/// What came of importing one playlist file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportedPlaylist {
	pub name: String,
	/// How many songs the playlist now has
	pub imported: usize,
	/// Entries that could not be matched to a song in the library, as written in the file.
	/// At most `MAX_REPORTED_SKIPPED` are kept.
	pub skipped: Vec<String>,
	/// How many entries could not be matched, including those not listed in `skipped`
	pub num_skipped: usize,
}

const MAX_REPORTED_SKIPPED: usize = 100;

pub type PlaylistModel = v1::PlaylistModel;
type PlaylistModelKey = v1::PlaylistModelKey;

pub mod v1 {

	use super::*;

	#[derive(Debug, Default, Serialize, Deserialize)]
	#[native_model(id = 1, version = 1)]
	#[native_db(primary_key(custom_id -> (&str, &str)))]
	pub struct PlaylistModel {
		#[secondary_key]
		pub owner: String,
		pub name: String,
		pub duration: Duration,
		pub num_songs_by_genre: BTreeMap<String, u32>,
		pub virtual_paths: Vec<PathBuf>,
	}

	impl PlaylistModel {
		fn custom_id(&self) -> (&str, &str) {
			(&self.owner, &self.name)
		}
	}
}

impl From<PlaylistModel> for PlaylistHeader {
	fn from(p: PlaylistModel) -> Self {
		Self {
			name: p.name,
			duration: p.duration,
			num_songs_by_genre: p.num_songs_by_genre.into_iter().collect(),
		}
	}
}

impl From<PlaylistModel> for Playlist {
	fn from(mut p: PlaylistModel) -> Self {
		let songs = p.virtual_paths.drain(0..).collect();
		Self {
			songs,
			header: p.into(),
		}
	}
}

impl Manager {
	pub fn new(
		config_manager: config::Manager,
		index_manager: index::Manager,
		db: ndb::Manager,
	) -> Self {
		Self {
			config_manager,
			index_manager,
			db,
		}
	}

	pub async fn list_playlists(&self, owner: &str) -> Result<Vec<PlaylistHeader>, Error> {
		spawn_blocking({
			let manager = self.clone();
			let owner = owner.to_owned();
			move || {
				let transaction = manager.db.r_transaction()?;
				let mut playlists = transaction
					.scan()
					.secondary::<PlaylistModel>(PlaylistModelKey::owner)?
					.range(owner.as_str()..=owner.as_str())?
					.filter_map(|p| p.ok())
					.map(PlaylistHeader::from)
					.collect::<Vec<_>>();

				let collator_options = {
					let mut o = CollatorOptions::default();
					o.strength = Some(Strength::Secondary);
					o
				};

				let collator_preferences = {
					let mut p = CollatorPreferences::default();
					p.numeric_ordering = Some(CollationNumericOrdering::True);
					p
				};

				let collator = Collator::try_new(collator_preferences, collator_options).unwrap();

				playlists.sort_by(|a, b| collator.compare(&a.name, &b.name));
				Ok(playlists)
			}
		})
		.await?
		.map_err(|e| Error::NativeDatabase(Box::new(e)))
	}

	pub async fn save_playlist(
		&self,
		name: &str,
		owner: &str,
		virtual_paths: Vec<PathBuf>,
	) -> Result<(), Error> {
		let songs = self
			.index_manager
			.get_songs(virtual_paths)
			.await
			.into_iter()
			.filter_map(|s| s.ok())
			.collect::<Vec<_>>();

		spawn_blocking({
			let manager = self.clone();
			let owner = owner.to_owned();
			let name = name.to_owned();
			move || {
				let transaction = manager.db.rw_transaction()?;

				let duration = songs
					.iter()
					.filter_map(|s| s.duration.map(|d| d as u64))
					.sum();

				let mut num_songs_by_genre = BTreeMap::<String, u32>::new();
				for song in &songs {
					for genre in &song.genres {
						*num_songs_by_genre.entry(genre.clone()).or_default() += 1;
					}
				}

				let virtual_paths = songs.into_iter().map(|s| s.virtual_path).collect();

				transaction.upsert::<PlaylistModel>(PlaylistModel {
					owner: owner.to_owned(),
					name: name.to_owned(),
					duration: Duration::from_secs(duration),
					num_songs_by_genre,
					virtual_paths,
				})?;

				transaction.commit()?;

				Ok(())
			}
		})
		.await?
		.map_err(|e| Error::NativeDatabase(Box::new(e)))
	}

	/// Points every playlist entry of `old` (a virtual path) at `new`, for all owners.
	/// Returns how many playlists were changed.
	pub async fn rename_song(&self, old: PathBuf, new: PathBuf) -> Result<usize, Error> {
		spawn_blocking({
			let manager = self.clone();
			move || {
				let transaction = manager.db.rw_transaction()?;
				let playlists = transaction
					.scan()
					.primary::<PlaylistModel>()?
					.all()?
					.filter_map(|p| p.ok())
					.filter(|p| p.virtual_paths.contains(&old))
					.collect::<Vec<_>>();
				let changed = playlists.len();
				for playlist in playlists {
					let mut updated = PlaylistModel {
						owner: playlist.owner.clone(),
						name: playlist.name.clone(),
						duration: playlist.duration,
						num_songs_by_genre: playlist.num_songs_by_genre.clone(),
						virtual_paths: playlist.virtual_paths.clone(),
					};
					for path in updated.virtual_paths.iter_mut().filter(|p| **p == old) {
						*path = new.clone();
					}
					transaction.update(playlist, updated)?;
				}
				transaction.commit()?;
				Ok(changed)
			}
		})
		.await?
		.map_err(|e| Error::NativeDatabase(Box::new(e)))
	}

	pub async fn read_playlist(&self, name: &str, owner: &str) -> Result<Playlist, Error> {
		spawn_blocking({
			let manager = self.clone();
			let owner = owner.to_owned();
			let name = name.to_owned();
			move || {
				let transaction = manager
					.db
					.r_transaction()
					.map_err(|e| Error::NativeDatabase(Box::new(e)))?;
				match transaction.get().primary::<PlaylistModel>((owner, name)) {
					Ok(Some(p)) => Ok(Playlist::from(p)),
					Ok(None) => Err(Error::PlaylistNotFound),
					Err(e) => Err(Error::NativeDatabase(Box::new(e))),
				}
			}
		})
		.await?
	}

	pub async fn delete_playlist(&self, name: &str, owner: &str) -> Result<(), Error> {
		spawn_blocking({
			let manager = self.clone();
			let owner = owner.to_owned();
			let name = name.to_owned();
			move || {
				let transaction = manager
					.db
					.rw_transaction()
					.map_err(|e| Error::NativeDatabase(Box::new(e)))?;
				let playlist = match transaction
					.get()
					.primary::<PlaylistModel>((owner.as_str(), name.as_str()))
				{
					Ok(Some(p)) => Ok(p),
					Ok(None) => Err(Error::PlaylistNotFound),
					Err(e) => Err(Error::NativeDatabase(Box::new(e))),
				}?;
				transaction
					.remove::<PlaylistModel>(playlist)
					.map_err(|e| Error::NativeDatabase(Box::new(e)))?;
				transaction
					.commit()
					.map_err(|e| Error::NativeDatabase(Box::new(e)))?;
				Ok(())
			}
		})
		.await?
	}

	pub async fn export_playlist(&self, name: &str, owner: &str) -> Result<Vec<u8>, Error> {
		let playlist = self.read_playlist(name, owner).await?;

		let real_paths = self
			.config_manager
			.resolve_virtual_paths(&playlist.songs)
			.await
			.into_iter()
			.collect::<Result<Vec<_>, _>>()?;
		let details = self.index_manager.get_songs(playlist.songs.clone()).await;

		let mut m3u = String::with_capacity(playlist.songs.len() * 192);
		m3u.push_str("#EXTM3U\n");
		m3u.push_str(&format!("#PLAYLIST:{}\n", single_line(name)));

		for (song, details) in real_paths.iter().zip(details) {
			// Length in seconds (-1 when unknown), then what a player should call the song
			let (seconds, label) = match details {
				Ok(d) => (d.duration.unwrap_or(-1), extinf_label(&d, song)),
				Err(_) => (-1, file_stem(song)),
			};
			m3u.push_str(&format!("#EXTINF:{seconds},{label}\n"));
			m3u.push_str(&song.to_string_lossy());
			m3u.push('\n');
		}

		Ok(m3u.into_bytes())
	}

	pub async fn export_playlists(&self, owner: &str) -> Result<Vec<u8>, Error> {
		let playlists = self.list_playlists(owner).await?;

		let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
		for header in playlists {
			let name = &header.name;
			let exported = self.export_playlist(name, owner).await?;
			zip.start_file(format!("{owner}-{name}.m3u8"), FileOptions::DEFAULT)
				.or(Err(Error::PlaylistExportZip))?;
			zip.write_all(&exported).or(Err(Error::PlaylistExportZip))?;
		}

		let zipped = zip
			.finish_into_readable()
			.or(Err(Error::PlaylistExportZip))?;
		Ok(zipped.into_inner().into_inner())
	}

	pub async fn import_playlists(
		&self,
		owner: &str,
		files: HashMap<String, Vec<u8>>,
	) -> Result<Vec<ImportedPlaylist>, Error> {
		let m3us = files
			.into_iter()
			.flat_map(|(name, data)| {
				if data.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
					read_zipped_playlists(&data)
				} else {
					match decode_text(data)
						.map_err(|_| Error::InvalidPlaylistTextEncoding(name.to_owned()))
					{
						Ok(data) => vec![Ok((name.to_owned(), data))],
						Err(e) => vec![Err(e)],
					}
				}
			})
			.collect::<Result<BTreeMap<String, String>, Error>>()?;

		let mut library: Option<LibraryPaths> = None;
		let mut imported = Vec::new();

		for (filename, data) in m3us {
			let playlist = parse_m3u(&data);
			let title = playlist
				.title
				.unwrap_or_else(|| title_from_filename(&filename));

			let mut virtual_paths = Vec::with_capacity(playlist.songs.len());
			let mut skipped = Vec::new();
			for song in &playlist.songs {
				// Paths on this machine are exact. Anything else (another computer's folders,
				// relative paths, a library moved elsewhere) is matched by its last components.
				let found = match self.config_manager.virtualize_path(song).await {
					Ok(path) => Some(path),
					Err(_) => {
						if library.is_none() {
							library = Some(self.library_paths().await);
						}
						library.as_ref().and_then(|l| l.find(song))
					}
				};
				match found {
					Some(path) => virtual_paths.push(path),
					None => skipped.push(song.to_string_lossy().into_owned()),
				}
			}

			// A playlist none of whose songs are here would only be an empty shell
			if !virtual_paths.is_empty() || playlist.songs.is_empty() {
				self.save_playlist(&title, owner, virtual_paths.clone())
					.await?;
			}

			let num_skipped = skipped.len();
			skipped.truncate(MAX_REPORTED_SKIPPED);
			imported.push(ImportedPlaylist {
				name: title,
				imported: virtual_paths.len(),
				skipped,
				num_skipped,
			});
		}

		Ok(imported)
	}

	async fn library_paths(&self) -> LibraryPaths {
		let mut paths = Vec::new();
		for mount in self.config_manager.get_mounts().await {
			if let Ok(found) = self.index_manager.flatten(PathBuf::from(mount.name)).await {
				paths.extend(found);
			}
		}
		LibraryPaths::new(paths)
	}
}

/// Songs of the library, findable by the last parts of their path.
struct LibraryPaths {
	songs: Vec<(PathBuf, Vec<String>)>,
	by_tail: HashMap<String, Vec<usize>>,
}

fn path_parts(path: &std::path::Path) -> Vec<String> {
	path.to_string_lossy()
		.split(['/', '\\'])
		.filter(|part| !part.is_empty() && *part != "." && !part.ends_with(':'))
		.map(str::to_lowercase)
		.collect()
}

fn tail_key(parts: &[String]) -> String {
	parts[parts.len() - 2..].join("/")
}

impl LibraryPaths {
	fn new(paths: Vec<PathBuf>) -> Self {
		let mut by_tail: HashMap<String, Vec<usize>> = HashMap::new();
		let songs: Vec<_> = paths
			.into_iter()
			.map(|path| {
				let parts = path_parts(&path);
				(path, parts)
			})
			.collect();
		for (index, (_, parts)) in songs.iter().enumerate() {
			if parts.len() >= 2 {
				by_tail.entry(tail_key(parts)).or_default().push(index);
			}
		}
		Self { songs, by_tail }
	}

	/// The song whose path ends like `path` does, preferring the longest match. The folder and
	/// the file name must both match, and the match must be unambiguous.
	fn find(&self, path: &std::path::Path) -> Option<PathBuf> {
		let parts = path_parts(path);
		if parts.len() < 2 {
			return None;
		}
		let candidates = self.by_tail.get(&tail_key(&parts))?;
		for length in (2..=parts.len()).rev() {
			let tail = &parts[parts.len() - length..];
			let matching: Vec<_> = candidates
				.iter()
				.filter(|&&i| self.songs[i].1.ends_with(tail))
				.collect();
			match matching.as_slice() {
				[] => continue,
				[only] => return Some(self.songs[**only].0.clone()),
				_ => return None,
			}
		}
		None
	}
}

fn single_line(text: &str) -> String {
	text.replace(['\r', '\n'], " ")
}

fn file_stem(path: &std::path::Path) -> String {
	path.file_stem()
		.map(|s| single_line(&s.to_string_lossy()))
		.unwrap_or_default()
}

fn extinf_label(song: &index::Song, path: &std::path::Path) -> String {
	let title = song
		.title
		.as_deref()
		.map(single_line)
		.filter(|t| !t.is_empty())
		.unwrap_or_else(|| file_stem(path));
	if song.artists.is_empty() {
		title
	} else {
		format!("{} - {}", single_line(&song.artists.join(", ")), title)
	}
}

/// Text of a playlist file: UTF-8, with or without a byte order mark.
fn decode_text(data: Vec<u8>) -> Result<String, std::string::FromUtf8Error> {
	let text = String::from_utf8(data)?;
	Ok(text
		.strip_prefix('\u{feff}')
		.map(str::to_owned)
		.unwrap_or(text))
}

fn title_from_filename(filename: &str) -> String {
	let name = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
	name.strip_suffix(".m3u8")
		.or_else(|| name.strip_suffix(".m3u"))
		.unwrap_or(name)
		.to_owned()
}

fn parse_m3u(data: &str) -> M3UPlaylist {
	let mut playlist = M3UPlaylist::default();

	for line in data.lines() {
		let line = line.trim();
		if line.is_empty() {
			continue;
		}
		if let Some(title) = line.strip_prefix("#PLAYLIST:") {
			playlist.title = Some(title.trim().to_owned());
		} else if line.starts_with('#') {
			// #EXTM3U, #EXTINF and other directives describe songs; the path is what counts
			continue;
		} else {
			let path = line.strip_prefix("file://").unwrap_or(line);
			playlist.songs.push(PathBuf::from(path));
		}
	}

	playlist
}

fn read_zipped_playlists(data: &Vec<u8>) -> Vec<Result<(String, String), Error>> {
	let Ok(mut zip) = ZipArchive::new(Cursor::new(data)) else {
		return vec![Err(Error::PlaylistImportZip)];
	};

	(0..zip.len())
		.map(|i| {
			zip.by_index(i)
				.map_err(|_| Error::PlaylistImportZip)
				.and_then(|mut file| {
					let filename = file
						.name()
						.map_err(|_| Error::PlaylistImportZip)?
						.into_owned();
					let mut content = String::new();
					file.read_to_string(&mut content)
						.map_err(|_| Error::InvalidPlaylistTextEncoding(filename.clone()))?;
					Ok((filename, content))
				})
		})
		.collect()
}

#[cfg(test)]
mod test {
	use std::collections::HashMap;
	use std::path::PathBuf;

	use crate::app::test::{self, Context};
	use crate::test_name;

	const TEST_USER: &str = "test_user";
	const TEST_PASSWORD: &str = "password";
	const TEST_PLAYLIST_NAME: &str = "Chill & Grill";
	const TEST_MOUNT_NAME: &str = "root";

	async fn list_all_songs(ctx: &Context) -> Vec<PathBuf> {
		let paths = ctx
			.index_manager
			.flatten(PathBuf::from(TEST_MOUNT_NAME))
			.await
			.unwrap()
			.into_iter()
			.collect::<Vec<_>>();

		assert_eq!(paths.len(), 13);
		paths
	}

	#[tokio::test]
	async fn save_playlist_golden_path() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.build()
			.await;

		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, Vec::new())
			.await
			.unwrap();

		let found_playlists = ctx
			.playlist_manager
			.list_playlists(TEST_USER)
			.await
			.unwrap();

		assert_eq!(found_playlists.len(), 1);
		assert_eq!(found_playlists[0].name.as_str(), TEST_PLAYLIST_NAME);
	}

	#[tokio::test]
	async fn save_playlist_is_idempotent() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;

		ctx.scanner.run_scan().await.unwrap();

		let songs = list_all_songs(&ctx).await;

		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, songs.clone())
			.await
			.unwrap();

		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, songs.clone())
			.await
			.unwrap();

		let playlist = ctx
			.playlist_manager
			.read_playlist(TEST_PLAYLIST_NAME, TEST_USER)
			.await
			.unwrap();
		assert_eq!(playlist.songs.len(), 13);
	}

	#[tokio::test]
	async fn delete_playlist_golden_path() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;

		ctx.scanner.run_scan().await.unwrap();
		let songs = list_all_songs(&ctx).await;

		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, songs)
			.await
			.unwrap();

		ctx.playlist_manager
			.delete_playlist(TEST_PLAYLIST_NAME, TEST_USER)
			.await
			.unwrap();

		let found_playlists = ctx
			.playlist_manager
			.list_playlists(TEST_USER)
			.await
			.unwrap();
		assert_eq!(found_playlists.len(), 0);
	}

	#[tokio::test]
	async fn read_playlist_golden_path() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;

		ctx.scanner.run_scan().await.unwrap();

		let songs = list_all_songs(&ctx).await;

		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, songs)
			.await
			.unwrap();

		let playlist = ctx
			.playlist_manager
			.read_playlist(TEST_PLAYLIST_NAME, TEST_USER)
			.await
			.unwrap();

		assert_eq!(playlist.songs.len(), 13);

		let first_song_path: PathBuf = [
			TEST_MOUNT_NAME,
			"Khemmis",
			"Hunted",
			"01 - Above The Water.mp3",
		]
		.iter()
		.collect();
		assert_eq!(playlist.songs[0], first_song_path);
	}

	#[tokio::test]
	async fn playlists_are_sorted_alphabetically() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;

		for name in ["ax", "b", "Ay", "B", "àz"] {
			ctx.playlist_manager
				.save_playlist(name, TEST_USER, Vec::new())
				.await
				.unwrap();
		}

		let playlists = ctx
			.playlist_manager
			.list_playlists(TEST_USER)
			.await
			.unwrap();

		let names = playlists
			.into_iter()
			.map(|p| p.name.to_string())
			.collect::<Vec<_>>();

		assert_eq!(names, vec!["ax", "Ay", "àz", "B", "b"]);
	}

	#[tokio::test]
	async fn export_import_playlist_zip() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;

		ctx.scanner.run_scan().await.unwrap();

		let songs = list_all_songs(&ctx).await;

		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, songs)
			.await
			.unwrap();

		let zip_data = ctx
			.playlist_manager
			.export_playlists(TEST_USER)
			.await
			.unwrap();

		ctx.playlist_manager
			.delete_playlist(TEST_PLAYLIST_NAME, TEST_USER)
			.await
			.unwrap();

		let playlists = ctx.playlist_manager.list_playlists(TEST_USER).await;
		assert!(playlists.unwrap().is_empty());

		let payload = HashMap::from_iter([("archive.zip".to_owned(), zip_data)]);
		ctx.playlist_manager
			.import_playlists(TEST_USER, payload)
			.await
			.unwrap();

		let playlist = ctx
			.playlist_manager
			.read_playlist(TEST_PLAYLIST_NAME, TEST_USER)
			.await
			.unwrap();

		assert_eq!(playlist.songs.len(), 13);

		let first_song_path: PathBuf = [
			TEST_MOUNT_NAME,
			"Khemmis",
			"Hunted",
			"01 - Above The Water.mp3",
		]
		.iter()
		.collect();
		assert_eq!(playlist.songs[0], first_song_path);
	}

	// Importing

	use super::{decode_text, parse_m3u, title_from_filename, LibraryPaths};

	#[test]
	fn parses_extended_m3u_with_windows_line_endings() {
		let text = "#EXTM3U\r\n#PLAYLIST: Road trip \r\n\r\n#EXTINF:123,Artist - Song\r\n/music/a/b.mp3\r\n\r\nfile:///music/c/d.flac\r\n";
		let playlist = parse_m3u(text);
		assert_eq!(playlist.title.as_deref(), Some("Road trip"));
		assert_eq!(
			playlist.songs,
			vec![
				PathBuf::from("/music/a/b.mp3"),
				PathBuf::from("/music/c/d.flac")
			]
		);
	}

	#[test]
	fn ignores_a_byte_order_mark() {
		let mut data = vec![0xEF, 0xBB, 0xBF];
		data.extend_from_slice("#PLAYLIST:x\na.mp3\n".as_bytes());
		let text = decode_text(data).unwrap();
		assert_eq!(parse_m3u(&text).title.as_deref(), Some("x"));
		assert!(decode_text(vec![0xff, 0xfe, 0x00]).is_err());
	}

	#[test]
	fn names_a_playlist_after_its_file_when_it_has_no_title() {
		assert_eq!(title_from_filename("dir/Road trip.m3u8"), "Road trip");
		assert_eq!(title_from_filename("C:\\x\\Road trip.m3u"), "Road trip");
		assert_eq!(title_from_filename("plain"), "plain");
	}

	#[test]
	fn finds_songs_by_the_end_of_their_path() {
		let library = LibraryPaths::new(vec![
			PathBuf::from("root/Khemmis/Hunted/01 - Above The Water.mp3"),
			PathBuf::from("root/Khemmis/Hunted/02 - Candlelight.mp3"),
			PathBuf::from("root/Other/Hunted/02 - Candlelight.mp3"),
		]);
		// Another machine's folders, other separators and case
		assert_eq!(
			library.find(&PathBuf::from(
				"D:\\Music\\khemmis\\HUNTED\\01 - above the water.MP3"
			)),
			Some(PathBuf::from(
				"root/Khemmis/Hunted/01 - Above The Water.mp3"
			))
		);
		// Relative to wherever the playlist was
		assert_eq!(
			library.find(&PathBuf::from("../Khemmis/Hunted/02 - Candlelight.mp3")),
			Some(PathBuf::from("root/Khemmis/Hunted/02 - Candlelight.mp3"))
		);
		// The same folder and file name under two artists cannot be told apart...
		assert_eq!(
			library.find(&PathBuf::from("Hunted/02 - Candlelight.mp3")),
			None
		);
		// ...unless more of the path is there
		assert_eq!(
			library.find(&PathBuf::from("/x/Other/Hunted/02 - Candlelight.mp3")),
			Some(PathBuf::from("root/Other/Hunted/02 - Candlelight.mp3"))
		);
		// A file name alone says too little, and unknown songs are not found
		assert_eq!(library.find(&PathBuf::from("02 - Candlelight.mp3")), None);
		assert_eq!(
			library.find(&PathBuf::from("Khemmis/Hunted/06 - Nothing.mp3")),
			None
		);
	}

	#[tokio::test]
	async fn imports_playlists_from_other_computers_and_reports_what_is_missing() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;
		ctx.scanner.run_scan().await.unwrap();

		let file = "\u{feff}#EXTM3U\r\n#PLAYLIST:From elsewhere\r\n\
			#EXTINF:1,Khemmis - Candlelight\r\nC:\\Users\\me\\Music\\Khemmis\\Hunted\\02 - Candlelight.mp3\r\n\
			../Khemmis/Hunted/05 - Hunted.mp3\r\n\
			/somewhere/Nobody/Nothing/00 - Gone.mp3\r\n";
		let files = HashMap::from_iter([("elsewhere.m3u8".to_owned(), file.as_bytes().to_vec())]);

		let report = ctx
			.playlist_manager
			.import_playlists(TEST_USER, files)
			.await
			.unwrap();
		assert_eq!(report.len(), 1);
		assert_eq!(report[0].name, "From elsewhere");
		assert_eq!(report[0].imported, 2);
		assert_eq!(report[0].num_skipped, 1);
		assert_eq!(
			report[0].skipped,
			vec!["/somewhere/Nobody/Nothing/00 - Gone.mp3"]
		);

		let playlist = ctx
			.playlist_manager
			.read_playlist("From elsewhere", TEST_USER)
			.await
			.unwrap();
		let expected: Vec<PathBuf> = vec![
			[TEST_MOUNT_NAME, "Khemmis", "Hunted", "02 - Candlelight.mp3"]
				.iter()
				.collect(),
			[TEST_MOUNT_NAME, "Khemmis", "Hunted", "05 - Hunted.mp3"]
				.iter()
				.collect(),
		];
		assert_eq!(playlist.songs, expected);
	}

	#[tokio::test]
	async fn does_not_save_a_playlist_when_none_of_its_songs_are_here() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;
		ctx.scanner.run_scan().await.unwrap();

		let file = "#PLAYLIST:Nothing here\n/other/Artist/Album/song.mp3\n";
		let files = HashMap::from_iter([("x.m3u8".to_owned(), file.as_bytes().to_vec())]);
		let report = ctx
			.playlist_manager
			.import_playlists(TEST_USER, files)
			.await
			.unwrap();
		assert_eq!(report[0].imported, 0);
		assert_eq!(report[0].num_skipped, 1);
		assert!(ctx
			.playlist_manager
			.list_playlists(TEST_USER)
			.await
			.unwrap()
			.is_empty());
	}

	#[tokio::test]
	async fn exports_the_length_and_name_of_songs() {
		let ctx = test::ContextBuilder::new(test_name!())
			.user(TEST_USER, TEST_PASSWORD, false)
			.mount(TEST_MOUNT_NAME, "test-data/small-collection")
			.build()
			.await;
		ctx.scanner.run_scan().await.unwrap();
		let songs = list_all_songs(&ctx).await;
		ctx.playlist_manager
			.save_playlist(TEST_PLAYLIST_NAME, TEST_USER, songs)
			.await
			.unwrap();

		let m3u = String::from_utf8(
			ctx.playlist_manager
				.export_playlist(TEST_PLAYLIST_NAME, TEST_USER)
				.await
				.unwrap(),
		)
		.unwrap();
		let lines: Vec<_> = m3u.lines().collect();
		assert_eq!(lines[0], "#EXTM3U");
		assert_eq!(lines[1], "#PLAYLIST:Chill & Grill");
		assert!(lines[2].starts_with("#EXTINF:"), "{}", lines[2]);
		assert!(lines[2].contains(" - "), "{}", lines[2]);
		// One description and one path for each of the 13 songs
		assert_eq!(lines.len(), 2 + 13 * 2);
	}
}
