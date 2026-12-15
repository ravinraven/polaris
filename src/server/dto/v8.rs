use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::app::{cast, config, index, peaks, playlist, scanner, state, tag_repair, thumbnail};
use std::{collections::HashMap, convert::From, path::PathBuf, time::UNIX_EPOCH};

#[derive(PartialEq, Eq, Debug, Serialize, Deserialize, ToSchema)]
pub struct Version {
	#[schema(examples(8))]
	pub major: i32,
	#[schema(examples(0))]
	pub minor: i32,
}

#[derive(PartialEq, Eq, Debug, Serialize, Deserialize, ToSchema)]
pub struct InitialSetup {
	#[schema(examples(true, false))]
	pub has_any_users: bool,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct Credentials {
	#[schema(examples("alice"))]
	pub username: String,
	#[schema(examples("secret_password!!"))]
	pub password: String,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct Authorization {
	#[schema(examples("alice"))]
	pub username: String,
	#[schema(
		examples("2U9OOdG2xAblxbhX1EhhjnjJJhw9SAeN1jIVdJ8UYGBBjgD73xeSFHECiYsB7ueBPwJ9ljR4WjlxU0jvcUw94LWbX2OHINKyvCneQgcf5YxjuXI8RTdqrxxTrpjR19p")
	)]
	pub token: String,
	#[schema(examples(true, false))]
	pub is_admin: bool,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct AuthQueryParameters {
	#[schema(
		examples("2U9OOdG2xAblxbhX1EhhjnjJJhw9SAeN1jIVdJ8UYGBBjgD73xeSFHECiYsB7ueBPwJ9ljR4WjlxU0jvcUw94LWbX2OHINKyvCneQgcf5YxjuXI8RTdqrxxTrpjR19p")
	)]
	pub auth_token: String,
}

#[derive(Serialize, Deserialize, IntoParams, ToSchema)]
pub struct ThumbnailOptions {
	pub size: Option<ThumbnailSize>,
	#[schema(examples(true, false))]
	pub pad: Option<bool>,
}

impl From<ThumbnailOptions> for thumbnail::Options {
	fn from(dto: ThumbnailOptions) -> Self {
		let mut options = thumbnail::Options::default();
		options.max_dimension = dto.size.map_or(options.max_dimension, Into::into);
		options.pad_to_square = dto.pad.unwrap_or(options.pad_to_square);
		options
	}
}

#[derive(Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(example = "small")]
pub enum ThumbnailSize {
	Tiny,
	Small,
	Large,
	Native,
}

#[allow(clippy::from_over_into)]
impl Into<Option<u32>> for ThumbnailSize {
	fn into(self) -> Option<u32> {
		match self {
			Self::Tiny => Some(40),
			Self::Small => Some(400),
			Self::Large => Some(1200),
			Self::Native => None,
		}
	}
}

pub type Peaks = Vec<u8>;

impl From<peaks::Peaks> for Peaks {
	fn from(p: peaks::Peaks) -> Self {
		p.interleaved
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PlaylistHeader {
	#[schema(examples("Hotel Lounge Jazz", "Chill Beats 🏝️"))]
	pub name: String,
	#[schema(examples(json!({ "Jazz": 2, "Classical": 11 })))]
	pub num_songs_by_genre: HashMap<String, u32>,
	#[schema(examples(2309))]
	/// Playlist duration in seconds
	pub duration: u64,
}

impl From<playlist::PlaylistHeader> for PlaylistHeader {
	fn from(header: playlist::PlaylistHeader) -> Self {
		Self {
			name: header.name.to_string(),
			num_songs_by_genre: header.num_songs_by_genre,
			duration: header.duration.as_secs(),
		}
	}
}

/// What importing one playlist file did
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ImportedPlaylist {
	#[schema(examples("Hotel Lounge Jazz"))]
	pub name: String,
	/// How many songs the playlist has now
	#[schema(examples(12))]
	pub imported: usize,
	/// Entries of the file that match no song in the library, as they are written there. Only
	/// the first hundred are listed.
	pub skipped: Vec<String>,
	/// How many entries match no song in the library, including those not listed
	#[schema(examples(0))]
	pub num_skipped: usize,
}

impl From<playlist::ImportedPlaylist> for ImportedPlaylist {
	fn from(p: playlist::ImportedPlaylist) -> Self {
		Self {
			name: p.name,
			imported: p.imported,
			skipped: p.skipped,
			num_skipped: p.num_skipped,
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Playlist {
	#[serde(flatten)]
	pub header: PlaylistHeader,
	pub songs: SongList,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct SavePlaylistInput {
	#[schema(value_type = Vec<String>, examples(json!(["my_music/destiny.mp3", "my_music/dancing_all_night.mp3"])))]
	pub tracks: Vec<PathBuf>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct User {
	#[schema(examples("alice"))]
	pub name: String,
	#[schema(examples(true, false))]
	pub is_admin: bool,
}

impl From<config::User> for User {
	fn from(u: config::User) -> Self {
		Self {
			name: u.name,
			is_admin: u.admin == Some(true),
		}
	}
}

/// An API key of the current user, as listed by the server. The key itself is never included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ApiKey {
	/// Identifies the key (eg. to revoke it). This is not the key and cannot be used to sign in.
	#[schema(examples("5d41402abc4b2a76"))]
	pub id: String,
	#[schema(examples("My phone"))]
	pub label: String,
	/// Creation time, in seconds since the Unix epoch.
	#[schema(examples(1767225600))]
	pub created_at: i64,
	/// Last time the key was used (at most hourly precision), in seconds since the Unix epoch.
	pub last_used_at: Option<i64>,
}

impl From<state::ApiKeyInfo> for ApiKey {
	fn from(k: state::ApiKeyInfo) -> Self {
		Self {
			id: k.id,
			label: k.label,
			created_at: k.created_at,
			last_used_at: k.last_used_at,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewApiKey {
	/// A name to recognize the key by, between 1 and 100 characters.
	#[schema(examples("My phone"))]
	pub label: String,
}

/// A newly created API key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CreatedApiKey {
	#[serde(flatten)]
	pub api_key: ApiKey,
	/// The secret key. This is the only time it is returned: the server keeps a hash of it.
	pub key: String,
}

impl From<state::CreatedApiKey> for CreatedApiKey {
	fn from(k: state::CreatedApiKey) -> Self {
		Self {
			api_key: k.info.into(),
			key: k.key,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewUser {
	#[schema(examples("alice"))]
	pub name: String,
	#[schema(examples("secret-password!!"))]
	pub password: String,
	#[schema(examples(true, false))]
	pub admin: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UserUpdate {
	#[schema(examples("secret-password!!"))]
	pub new_password: Option<String>,
	#[schema(examples(true, false))]
	pub new_is_admin: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, ToSchema)]
pub struct MountDir {
	#[schema(value_type = String, examples("/home/alice/music", "C:\\Users\\alice\\Documents\\Music"))]
	pub source: PathBuf,
	#[schema(examples("my_music", "root"))]
	pub name: String,
}

impl From<MountDir> for config::storage::MountDir {
	fn from(m: MountDir) -> Self {
		Self {
			name: m.name,
			source: m.source,
		}
	}
}

impl From<config::MountDir> for MountDir {
	fn from(m: config::MountDir) -> Self {
		Self {
			name: m.name,
			source: m.source,
		}
	}
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewSettings {
	#[schema(examples("Folder.(jpeg|jpg|png)"))]
	pub album_art_pattern: Option<String>,
	#[schema(examples("https://myddnsprovider.com?token=abcdef"))]
	pub ddns_update_url: Option<String>,
	/// Serves the OpenSubsonic API at `/rest`. Disabled by default.
	pub opensubsonic_enabled: Option<bool>,
	/// Lets users play music on Chromecast devices. Disabled by default.
	pub chromecast_enabled: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Settings {
	#[schema(examples("Folder.(jpeg|jpg|png)"))]
	pub album_art_pattern: String,
	#[schema(examples("https://myddnsprovider.com?token=abcdef"))]
	pub ddns_update_url: String,
	/// Whether the OpenSubsonic API is served at `/rest`.
	#[serde(default)]
	pub opensubsonic_enabled: bool,
	/// Whether users can play music on Chromecast devices.
	#[serde(default)]
	pub chromecast_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum IndexState {
	OutOfDate,
	InProgress,
	UpToDate,
}

impl From<scanner::State> for IndexState {
	fn from(state: scanner::State) -> Self {
		match state {
			scanner::State::Initial => Self::OutOfDate,
			scanner::State::Pending => Self::OutOfDate,
			scanner::State::InProgress => Self::InProgress,
			scanner::State::UpToDate => Self::UpToDate,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IndexStatus {
	state: IndexState,
	#[schema(examples(1736929092))]
	last_start_time: Option<u64>,
	#[schema(examples(1736929992))]
	last_end_time: Option<u64>,
	#[schema(examples(289))]
	num_songs_indexed: u32,
}

impl From<scanner::Status> for IndexStatus {
	fn from(s: scanner::Status) -> Self {
		Self {
			state: s.state.into(),
			last_start_time: s
				.last_start_time
				.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
				.map(|d| d.as_millis() as u64),
			last_end_time: s
				.last_end_time
				.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
				.map(|d| d.as_millis() as u64),
			num_songs_indexed: s.num_songs_indexed,
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Song {
	#[schema(value_type = String, examples("my_music/destiny.mp3"))]
	pub path: PathBuf,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples(1))]
	pub track_number: Option<i64>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples(1))]
	pub disc_number: Option<i64>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples("Destiny", "Dancing All Night"))]
	pub title: Option<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["Stratovarius"]), json!(["Cool Groove", "Smooth Doot"])))]
	pub artists: Vec<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["Stratovarius"]), json!(["Various Artists"])))]
	pub album_artists: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples(2018))]
	pub year: Option<i64>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples("Swing Tunes"))]
	pub album: Option<String>,
	#[schema(value_type = Option<String>)]
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples("/my_music/destiny.jpg"))]
	pub artwork: Option<PathBuf>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	/// Duration in seconds
	#[schema(examples(192))]
	pub duration: Option<i64>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["John Writer", "Isabel Editor"])))]
	pub lyricists: Vec<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["Jane Composer"])))]
	pub composers: Vec<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["Jazz", "Classical"])))]
	pub genres: Vec<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["Ninja Tuna"])))]
	pub labels: Vec<String>,
}

impl From<index::Song> for Song {
	fn from(s: index::Song) -> Self {
		Self {
			path: s.virtual_path,
			track_number: s.track_number,
			disc_number: s.disc_number,
			title: s.title,
			artists: s.artists,
			album_artists: s.album_artists,
			year: s.year,
			album: s.album,
			artwork: s.artwork,
			duration: s.duration,
			lyricists: s.lyricists,
			composers: s.composers,
			genres: s.genres,
			labels: s.labels,
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SongList {
	#[schema(value_type = Vec<String>, examples(json!(["my_music/destiny.mp3", "my_music/sos.mp3"])))]
	pub paths: Vec<PathBuf>,
	/// Detailed metadata about the first few hundred songs listed in `.paths`
	pub first_songs: Vec<Song>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BrowserEntry {
	#[schema(value_type = String, examples("my_music/stratovarius/destiny"))]
	pub path: PathBuf,
	#[schema(examples(true, false))]
	pub is_directory: bool,
}

impl From<index::File> for BrowserEntry {
	fn from(file: index::File) -> Self {
		match file {
			index::File::Directory(d) => Self {
				is_directory: true,
				path: d,
			},
			index::File::Song(s) => Self {
				is_directory: false,
				path: s,
			},
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreHeader {
	#[schema(examples("Jazz", "Classical"))]
	pub name: String,
}

impl From<index::GenreHeader> for GenreHeader {
	fn from(g: index::GenreHeader) -> Self {
		Self {
			name: g.name.to_string(),
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Genre {
	#[serde(flatten)]
	pub header: GenreHeader,
	#[schema(examples(json!({ "Jazz": 20, "Classical": 90 })))]
	pub related_genres: HashMap<String, u32>,
	pub main_artists: Vec<ArtistHeader>,
	pub recently_added: Vec<AlbumHeader>,
}

impl From<index::Genre> for Genre {
	fn from(mut genre: index::Genre) -> Self {
		let main_artists = {
			genre.artists.sort_by_key(|a| {
				-(a.num_songs_by_genre
					.get(&genre.header.name)
					.copied()
					.unwrap_or_default() as i32)
			});
			genre
				.artists
				.into_iter()
				.take(20)
				.map(|a| a.into())
				.collect()
		};

		let recently_added = {
			genre.albums.sort_by_key(|a| -a.date_added);
			genre
				.albums
				.into_iter()
				.take(20)
				.map(|a| a.into())
				.collect()
		};

		Self {
			header: GenreHeader::from(genre.header),
			related_genres: genre.related_genres,
			main_artists,
			recently_added,
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistHeader {
	#[schema(examples("Stratovarius", "Parov Stelar"))]
	pub name: String,
	#[schema(examples(0, 5))]
	pub num_albums_as_performer: u32,
	#[schema(examples(0, 5))]
	pub num_albums_as_additional_performer: u32,
	#[schema(examples(0, 5))]
	pub num_albums_as_composer: u32,
	#[schema(examples(0, 5))]
	pub num_albums_as_lyricist: u32,
	#[schema(examples(json!({ "Jazz": 2, "Classical": 11 })))]
	pub num_songs_by_genre: HashMap<String, u32>,
	#[schema(examples(12))]
	pub num_songs: u32,
}

impl From<index::ArtistHeader> for ArtistHeader {
	fn from(a: index::ArtistHeader) -> Self {
		Self {
			name: a.name.to_string(),
			num_albums_as_performer: a.num_albums_as_performer,
			num_albums_as_additional_performer: a.num_albums_as_additional_performer,
			num_albums_as_composer: a.num_albums_as_composer,
			num_albums_as_lyricist: a.num_albums_as_lyricist,
			num_songs_by_genre: a.num_songs_by_genre,
			num_songs: a.num_songs,
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Artist {
	#[serde(flatten)]
	pub header: ArtistHeader,
	pub albums: Vec<ArtistAlbum>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArtistAlbum {
	#[serde(flatten)]
	pub album: AlbumHeader,
	pub contributions: Vec<Contribution>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Contribution {
	#[schema(examples(true, false))]
	pub performer: bool,
	#[schema(examples(true, false))]
	pub composer: bool,
	#[schema(examples(true, false))]
	pub lyricist: bool,
}

impl From<index::Artist> for Artist {
	fn from(artist: index::Artist) -> Self {
		let artist_name = artist.header.name.clone();
		let convert_album = |album: index::Album| ArtistAlbum {
			contributions: album
				.songs
				.iter()
				.map(|song| Contribution {
					performer: song.artists.contains(&artist_name)
						|| song.album_artists.contains(&artist_name),
					composer: song.composers.contains(&artist_name),
					lyricist: song.lyricists.contains(&artist_name),
				})
				.collect(),
			album: AlbumHeader::from(album.header),
		};
		Self {
			header: ArtistHeader::from(artist.header),
			albums: artist.albums.into_iter().map(convert_album).collect(),
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AlbumHeader {
	#[schema(examples("Destiny", "Swing Tunes"))]
	pub name: String,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(value_type = String, examples("my_music/destiny.jpg"))]
	pub artwork: Option<PathBuf>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	#[schema(examples(json!(["Stratovarius"]), json!(["Various Artists"]), json!(["Shirley Music", "Chris Solo"])))]
	pub main_artists: Vec<String>,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(examples(2010, 2024))]
	pub year: Option<i64>,
}

impl From<index::AlbumHeader> for AlbumHeader {
	fn from(a: index::AlbumHeader) -> Self {
		Self {
			name: a.name,
			artwork: a.artwork,
			main_artists: a.artists,
			year: a.year,
		}
	}
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Album {
	#[serde(flatten)]
	pub header: AlbumHeader,
	pub songs: Vec<Song>,
}

impl From<index::Album> for Album {
	fn from(mut a: index::Album) -> Self {
		let songs = a.songs.drain(..).map(|s| s.into()).collect();
		Self {
			header: a.header.into(),
			songs,
		}
	}
}

/// A legacy codepage that tags may have been saved in. Text saved as UTF-8 but labelled as
/// Latin-1 is always repaired, whichever codepage is chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LegacyEncoding {
	/// Windows-874 / TIS-620
	Thai,
	/// Windows-1251
	Cyrillic,
	/// Windows-1253
	Greek,
	/// Windows-1255
	Hebrew,
	/// Windows-1256
	Arabic,
	/// Shift_JIS
	Japanese,
	/// GBK / GB2312
	ChineseSimplified,
	/// Big5
	ChineseTraditional,
	/// EUC-KR
	Korean,
}

impl From<LegacyEncoding> for tag_repair::LegacyEncoding {
	fn from(e: LegacyEncoding) -> Self {
		match e {
			LegacyEncoding::Thai => Self::Thai,
			LegacyEncoding::Cyrillic => Self::Cyrillic,
			LegacyEncoding::Greek => Self::Greek,
			LegacyEncoding::Hebrew => Self::Hebrew,
			LegacyEncoding::Arabic => Self::Arabic,
			LegacyEncoding::Japanese => Self::Japanese,
			LegacyEncoding::ChineseSimplified => Self::ChineseSimplified,
			LegacyEncoding::ChineseTraditional => Self::ChineseTraditional,
			LegacyEncoding::Korean => Self::Korean,
		}
	}
}

impl From<tag_repair::LegacyEncoding> for LegacyEncoding {
	fn from(e: tag_repair::LegacyEncoding) -> Self {
		match e {
			tag_repair::LegacyEncoding::Thai => Self::Thai,
			tag_repair::LegacyEncoding::Cyrillic => Self::Cyrillic,
			tag_repair::LegacyEncoding::Greek => Self::Greek,
			tag_repair::LegacyEncoding::Hebrew => Self::Hebrew,
			tag_repair::LegacyEncoding::Arabic => Self::Arabic,
			tag_repair::LegacyEncoding::Japanese => Self::Japanese,
			tag_repair::LegacyEncoding::ChineseSimplified => Self::ChineseSimplified,
			tag_repair::LegacyEncoding::ChineseTraditional => Self::ChineseTraditional,
			tag_repair::LegacyEncoding::Korean => Self::Korean,
		}
	}
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, IntoParams, ToSchema)]
pub struct TagIssuesParameters {
	/// Try every supported codepage and report each plausible reading. Takes precedence
	/// over `encoding`.
	#[serde(default)]
	pub auto: bool,
	/// The legacy codepage to look for, if any
	pub encoding: Option<LegacyEncoding>,
}

impl From<&TagIssuesParameters> for tag_repair::Detection {
	fn from(p: &TagIssuesParameters) -> Self {
		match (p.auto, p.encoding) {
			(true, _) => Self::Auto,
			(false, Some(e)) => Self::Codepage(e.into()),
			(false, None) => Self::Utf8Only,
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TagField {
	Title,
	Artist,
	AlbumArtist,
	Album,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TagIssueConfidence {
	/// The corrected text also appears in the file name
	High,
	/// The text decodes cleanly as Thai but nothing else confirms it
	Medium,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TagFix {
	pub field: TagField,
	#[schema(examples("»ÅÒÂ·Ò§"))]
	pub current: String,
	#[schema(examples("ปลายทาง"))]
	pub proposed: String,
	/// The encoding the original bytes were decoded with
	#[schema(examples("UTF-8", "windows-874", "Shift_JIS"))]
	pub decoded_as: String,
}

/// One plausible reading of a song's broken tags
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TagIssueCandidate {
	/// The legacy codepage this reading uses. Absent when it only repairs UTF-8 text.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub encoding: Option<LegacyEncoding>,
	pub confidence: TagIssueConfidence,
	pub fixes: Vec<TagFix>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TagIssue {
	#[schema(value_type = String, examples("my_music/destiny.mp3"))]
	pub path: PathBuf,
	/// Every plausible reading (at least one). There are several only with `auto`.
	pub candidates: Vec<TagIssueCandidate>,
	/// Index in `candidates` of the reading to use. Absent when the readings are too
	/// ambiguous to pick one: an administrator has to choose.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub suggested: Option<usize>,
}

impl From<tag_repair::TagIssue> for TagIssue {
	fn from(i: tag_repair::TagIssue) -> Self {
		Self {
			path: i.path,
			candidates: i
				.candidates
				.into_iter()
				.map(|c| TagIssueCandidate {
					encoding: c.encoding.map(Into::into),
					confidence: match c.confidence {
						tag_repair::Confidence::High => TagIssueConfidence::High,
						tag_repair::Confidence::Medium => TagIssueConfidence::Medium,
					},
					fixes: c.fixes.into_iter().map(Into::into).collect(),
				})
				.collect(),
			suggested: i.suggested,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RetagFile {
	#[schema(value_type = String, examples("my_music/destiny.mp3"))]
	pub path: PathBuf,
	/// The legacy codepage to read this file's broken text with (the `encoding` of the
	/// chosen candidate). Absent to only repair UTF-8 text.
	#[serde(default)]
	pub encoding: Option<LegacyEncoding>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RetagInput {
	pub files: Vec<RetagFile>,
	/// Only report what would change. Defaults to `true`: writing must be asked for explicitly.
	#[serde(default = "default_true")]
	pub dry_run: bool,
}

fn default_true() -> bool {
	true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RetagStatus {
	WouldFix,
	Fixed,
	NothingToFix,
	Unsupported,
	Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RetagResult {
	#[schema(value_type = String, examples("my_music/destiny.mp3"))]
	pub path: PathBuf,
	pub status: RetagStatus,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error: Option<String>,
	pub fixes: Vec<TagFix>,
	/// Where the original file was copied on the server before it was modified
	#[serde(default, skip_serializing_if = "Option::is_none")]
	#[schema(value_type = Option<String>)]
	pub backup_path: Option<PathBuf>,
}

impl From<tag_repair::FileRepair> for RetagResult {
	fn from(r: tag_repair::FileRepair) -> Self {
		let (status, error) = match r.status {
			tag_repair::RepairStatus::WouldFix => (RetagStatus::WouldFix, None),
			tag_repair::RepairStatus::Fixed => (RetagStatus::Fixed, None),
			tag_repair::RepairStatus::NothingToFix => (RetagStatus::NothingToFix, None),
			tag_repair::RepairStatus::Unsupported => (RetagStatus::Unsupported, None),
			tag_repair::RepairStatus::Failed(e) => (RetagStatus::Failed, Some(e)),
		};
		Self {
			path: r.path,
			status,
			error,
			fixes: r.fixes.into_iter().map(Into::into).collect(),
			backup_path: r.backup_path,
		}
	}
}

impl From<tag_repair::FieldFix> for TagFix {
	fn from(f: tag_repair::FieldFix) -> Self {
		Self {
			field: match f.field {
				tag_repair::Field::Title => TagField::Title,
				tag_repair::Field::Artist => TagField::Artist,
				tag_repair::Field::AlbumArtist => TagField::AlbumArtist,
				tag_repair::Field::Album => TagField::Album,
			},
			current: f.current,
			proposed: f.proposed,
			decoded_as: f.decoded_as.to_owned(),
		}
	}
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RenameFileInput {
	#[schema(value_type = String, examples("my_music/destiny.mp3"))]
	pub path: PathBuf,
	/// New file name (not a path). Must not contain `/` or `\\`.
	#[schema(examples("destiny_remastered.mp3"))]
	pub new_name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RenameFileOutput {
	#[schema(value_type = String, examples("my_music/destiny_remastered.mp3"))]
	pub path: PathBuf,
}

#[derive(Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct GetSongsBulkInput {
	#[schema(value_type = Vec<String>, examples(json!(["my_music/destiny.mp3", "my_music/sos.mp3"])))]
	pub paths: Vec<PathBuf>,
}

#[derive(Default, Serialize, Deserialize, ToSchema)]
pub struct GetSongsBulkOutput {
	pub songs: Vec<Song>,
	/// Path to requested songs that could not be found in the collection
	#[schema(value_type = Vec<String>, examples(json!(["my_music/destiny.mp3", "my_music/sos.mp3"])))]
	pub not_found: Vec<PathBuf>,
}

#[derive(Clone, Serialize, Deserialize, IntoParams, ToSchema)]
pub struct GetRandomAlbumsParameters {
	#[schema(examples(976878))]
	pub seed: Option<u64>,
	#[schema(examples(0, 100))]
	pub offset: Option<usize>,
	#[schema(examples(100, 1000))]
	pub count: Option<usize>,
}

#[derive(Clone, Serialize, Deserialize, IntoParams, ToSchema)]
pub struct GetRecentAlbumsParameters {
	#[schema(examples(0, 100))]
	pub offset: Option<usize>,
	#[schema(examples(100, 1000))]
	pub count: Option<usize>,
}

/// A Chromecast device Polaris can play on
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CastDevice {
	/// Identifies the device in other cast requests
	#[schema(examples("5f1c0f2d8d7a4b6c9f3e2a1b0c9d8e7f"))]
	pub id: String,
	#[schema(examples("Living Room speaker"))]
	pub name: String,
	#[schema(examples("Chromecast Audio"))]
	pub model: Option<String>,
	#[schema(examples("192.168.1.42:8009"))]
	pub address: String,
	/// Whether the device comes from the configuration file, instead of being found on the network
	pub configured: bool,
}

impl From<cast::Device> for CastDevice {
	fn from(d: cast::Device) -> Self {
		Self {
			id: d.id,
			name: d.name,
			model: d.model,
			address: d.address.to_string(),
			configured: d.configured,
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum CastState {
	/// Reaching the device and starting its player
	Connecting,
	/// The device is being given songs to play
	Loading,
	Buffering,
	Playing,
	Paused,
	/// Nothing is playing, either because the cast is over or because the song failed
	Idle,
}

impl From<cast::PlayerState> for CastState {
	fn from(s: cast::PlayerState) -> Self {
		match s {
			cast::PlayerState::Connecting => Self::Connecting,
			cast::PlayerState::Loading => Self::Loading,
			cast::PlayerState::Buffering => Self::Buffering,
			cast::PlayerState::Playing => Self::Playing,
			cast::PlayerState::Paused => Self::Paused,
			cast::PlayerState::Idle => Self::Idle,
		}
	}
}

/// What a Chromecast device is playing for a user
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CastSession {
	pub device: CastDevice,
	/// The user who started this cast
	pub owner: String,
	pub state: CastState,
	/// The cast is over, nothing is playing anymore
	pub ended: bool,
	/// What went wrong, if something did
	pub error: Option<String>,
	/// Songs of the cast, in order
	#[schema(value_type = Vec<String>)]
	pub queue: Vec<PathBuf>,
	/// Position in `queue` of the current song
	#[schema(examples(0))]
	pub index: usize,
	/// Seconds played of the current song
	#[schema(examples(42.5))]
	pub position: f64,
	/// Length of the current song in seconds, once the device knows it
	pub duration: Option<f64>,
	/// Between 0 and 1
	#[schema(examples(0.5))]
	pub volume: f64,
	pub muted: bool,
}

impl From<cast::SessionInfo> for CastSession {
	fn from(s: cast::SessionInfo) -> Self {
		Self {
			position: s.current_position(),
			device: s.device.into(),
			owner: s.owner,
			state: s.status.state.into(),
			ended: s.status.ended,
			error: s.status.error,
			queue: s.queue,
			index: s.status.index,
			duration: s.status.duration,
			volume: s.status.volume,
			muted: s.status.muted,
		}
	}
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct StartCastInput {
	/// Which device to play on, from the list of devices
	pub device_id: String,
	/// The songs to play, in order. What the device was playing is replaced.
	#[schema(value_type = Vec<String>, examples(json!(["my_music/destiny.mp3", "my_music/dancing_all_night.mp3"])))]
	pub paths: Vec<PathBuf>,
	/// Which of `paths` to start with. Defaults to the first.
	pub index: Option<usize>,
	/// Seconds into the first song to start at
	pub position: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkippedCastSong {
	#[schema(value_type = String)]
	pub path: PathBuf,
	#[schema(examples("format not supported by Chromecast"))]
	pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct StartCastOutput {
	pub session: CastSession,
	/// Songs that were left out of the cast
	pub skipped: Vec<SkippedCastSong>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CastAction {
	Play,
	Pause,
	/// Next song of the queue
	Next,
	/// Previous song of the queue
	Previous,
	/// Go to the song at `index`
	Jump,
	/// Go to `seconds` in the current song
	Seek,
	/// Set the volume to `level`
	Volume,
	/// Mute or unmute, according to `muted`
	Mute,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CastControlInput {
	pub action: CastAction,
	/// Required by `jump`
	pub index: Option<usize>,
	/// Required by `seek`
	pub seconds: Option<f64>,
	/// Required by `volume`, between 0 and 1
	pub level: Option<f64>,
	/// Required by `mute`
	pub muted: Option<bool>,
}
