use std::collections::HashMap;
use std::path::PathBuf;

use axum::{
	extract::{multipart::MultipartError, DefaultBodyLimit, Multipart, Path, Query, State},
	response::IntoResponse,
	routing::get,
	Json,
};
use axum_extra::headers::Range;
use axum_extra::TypedHeader;
use axum_range::{KnownSize, Ranged};
use http::{header, HeaderMap};
use regex::Regex;
use tower_http::{compression::CompressionLayer, CompressionLevel};
use utoipa_axum::{router::OpenApiRouter, routes};

use crate::{
	app::{
		auth, cast, config, ddns, index, peaks, playlist, scanner, state, tag_repair, thumbnail,
		App,
	},
	server::{
		dto, error::APIError, APIMajorVersion, API_ARRAY_SEPARATOR, API_MAJOR_VERSION,
		API_MINOR_VERSION,
	},
};

use super::auth::{AdminRights, Auth};

pub fn router() -> OpenApiRouter<App> {
	OpenApiRouter::new()
		// Configuration
		.routes(routes!(get_version))
		.routes(routes!(get_initial_setup))
		.routes(routes!(get_settings, put_settings))
		.routes(routes!(get_mount_dirs, put_mount_dirs))
		.routes(routes!(post_trigger_index))
		.routes(routes!(get_index_status))
		.routes(routes!(put_rename_file))
		.routes(routes!(get_tag_issues))
		.routes(routes!(post_retag))
		// User management
		.routes(routes!(post_auth))
		.routes(routes!(post_user))
		.routes(routes!(delete_user, put_user))
		.routes(routes!(get_users))
		.routes(routes!(get_api_keys, post_api_key))
		.routes(routes!(delete_api_key))
		// File browser
		.routes(routes!(get_browse_root))
		.routes(routes!(get_browse))
		.routes(routes!(get_flatten_root))
		.routes(routes!(get_flatten))
		// Semantic
		.routes(routes!(get_albums))
		.routes(routes!(get_recent_albums))
		.routes(routes!(get_random_albums))
		.routes(routes!(get_artists))
		.routes(routes!(get_artist))
		.routes(routes!(get_album))
		.routes(routes!(get_genres))
		.routes(routes!(get_genre))
		.routes(routes!(get_genre_albums))
		.routes(routes!(get_genre_artists))
		.routes(routes!(get_genre_songs))
		.route("/random", get(get_random_albums)) // Deprecated
		.route("/recent", get(get_recent_albums)) // Deprecated
		// Search
		.routes(routes!(get_search))
		// Playlist management
		.routes(routes!(get_playlists))
		.routes(routes!(put_playlist, get_playlist, delete_playlist))
		.routes(routes!(export_playlists))
		.routes(routes!(import_playlists))
		// Chromecast
		.routes(routes!(get_cast_devices))
		.routes(routes!(get_cast_sessions, post_cast_session))
		.routes(routes!(get_cast_session, delete_cast_session))
		.routes(routes!(post_cast_control))
		// Media
		.routes(routes!(get_songs))
		.routes(routes!(get_peaks))
		.routes(routes!(get_thumbnail))
		// Layers
		.layer(CompressionLayer::new().quality(CompressionLevel::Fastest))
		.layer(DefaultBodyLimit::max(10 * 1024 * 1024)) // 10MB
		// Uncompressed
		.routes(routes!(get_audio))
}

#[utoipa::path(
	get,
	path = "/version",
	tag = "Configuration",
	description = "Returns the latest Polaris API version supported by this server.\n\nThe specification of this endpoint is guaranteed to remain consistent all API versions.",
	responses(
		(status = 200, body = dto::Version),
	),
)]
async fn get_version() -> Json<dto::Version> {
	let current_version = dto::Version {
		major: API_MAJOR_VERSION,
		minor: API_MINOR_VERSION,
	};
	Json(current_version)
}

#[utoipa::path(
	get,
	path = "/initial_setup",
	tag = "Configuration",
	description = "Returns the current state of the initial setup flow.",
	responses(
		(status = 200, body = dto::InitialSetup),
	),
)]
async fn get_initial_setup(
	State(config_manager): State<config::Manager>,
) -> Result<Json<dto::InitialSetup>, APIError> {
	let initial_setup = {
		let users = config_manager.get_users().await;
		let has_any_admin = users.iter().any(|u| u.admin == Some(true));
		dto::InitialSetup {
			has_any_users: has_any_admin,
		}
	};
	Ok(Json(initial_setup))
}

#[utoipa::path(
	get,
	path = "/settings",
	tag = "Configuration",
	description = "Reads current server settings.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = dto::Settings),
	),
)]
async fn get_settings(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
) -> Result<Json<dto::Settings>, APIError> {
	let settings = dto::Settings {
		album_art_pattern: config_manager
			.get_index_album_art_pattern()
			.await
			.as_str()
			.to_owned(),
		ddns_update_url: config_manager
			.get_ddns_update_url()
			.await
			.as_ref()
			.map(http::Uri::to_string)
			.unwrap_or_default(),
		opensubsonic_enabled: config_manager.get_opensubsonic_enabled().await,
		chromecast_enabled: config_manager.get_chromecast_enabled().await,
	};
	Ok(Json(settings))
}

#[utoipa::path(
	put,
	path = "/settings",
	tag = "Configuration",
	description = "Amends the server settings. \n\n`null` fields are left unchanged.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::NewSettings,
)]
async fn put_settings(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
	State(ddns_manager): State<ddns::Manager>,
	Json(new_settings): Json<dto::NewSettings>,
) -> Result<(), APIError> {
	if let Some(pattern) = new_settings.album_art_pattern {
		let Ok(regex) = Regex::new(&pattern) else {
			return Err(APIError::InvalidAlbumArtPattern);
		};
		config_manager.set_index_album_art_pattern(regex).await?;
	}

	if let Some(url_string) = new_settings.ddns_update_url {
		let uri = match url_string.trim() {
			"" => None,
			u => Some(http::Uri::try_from(u).or(Err(APIError::InvalidDDNSURL))?),
		};
		config_manager.set_ddns_update_url(uri).await?;
		ddns_manager.update_ddns().await?;
	}

	if let Some(enabled) = new_settings.opensubsonic_enabled {
		config_manager.set_opensubsonic_enabled(enabled).await?;
	}

	if let Some(enabled) = new_settings.chromecast_enabled {
		config_manager.set_chromecast_enabled(enabled).await?;
	}

	Ok(())
}

#[utoipa::path(
	get,
	path = "/mount_dirs",
	tag = "Configuration",
	description = "Returns the list of directories Polaris indexes music from.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::MountDir>),
	),
)]
async fn get_mount_dirs(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
) -> Result<Json<Vec<dto::MountDir>>, APIError> {
	let mount_dirs = config_manager.get_mounts().await;
	let mount_dirs = mount_dirs.into_iter().map(|m| m.into()).collect();
	Ok(Json(mount_dirs))
}

#[utoipa::path(
	put,
	path = "/mount_dirs",
	tag = "Configuration",
	description = "Replaces the list of directories Polaris indexes music from.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = Vec<dto::MountDir>,
)]
async fn put_mount_dirs(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
	new_mount_dirs: Json<Vec<dto::MountDir>>,
) -> Result<(), APIError> {
	let new_mount_dirs: Vec<config::storage::MountDir> =
		new_mount_dirs.iter().cloned().map(|m| m.into()).collect();
	config_manager.set_mounts(new_mount_dirs).await?;
	Ok(())
}

#[utoipa::path(
	post,
	path = "/auth",
	tag = "User Management",
	description = "Signs in a user. Tokens returned by this endpoint are required by most other endpoints.",
	responses(
		(status = 200, body = dto::Authorization),
		(status = 401),
	),
)]
async fn post_auth(
	State(config_manager): State<config::Manager>,
	credentials: Json<dto::Credentials>,
) -> Result<Json<dto::Authorization>, APIError> {
	let username = credentials.username.clone();

	let auth::Token(token) = config_manager
		.login(&credentials.username, &credentials.password)
		.await?;
	let user = config_manager.get_user(&credentials.username).await?;
	let is_admin = user.is_admin();

	let authorization = dto::Authorization {
		username: username.clone(),
		token,
		is_admin,
	};

	Ok(Json(authorization))
}

#[utoipa::path(
	get,
	path = "/users",
	tag = "User Management",
	description = "Lists existing user accounts.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::User>),
	),
)]
async fn get_users(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
) -> Result<Json<Vec<dto::User>>, APIError> {
	let users = config_manager.get_users().await;
	let users = users.into_iter().map(|u| u.into()).collect();
	Ok(Json(users))
}

#[utoipa::path(
	post,
	path = "/user",
	tag = "User Management",
	description = "Creates a new user account.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::NewUser,
	responses(
		(status = 200),
		(status = 400),
		(status = 409)
	)
)]
async fn post_user(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
	Json(new_user): Json<dto::NewUser>,
) -> Result<(), APIError> {
	config_manager
		.create_user(&new_user.name, &new_user.password, new_user.admin)
		.await?;
	Ok(())
}

const MAX_API_KEY_LABEL_LENGTH: usize = 100;
const MAX_API_KEYS_PER_USER: usize = 100;

#[utoipa::path(
	get,
	path = "/api_keys",
	tag = "User Management",
	description = "Lists the API keys of the current user.\n\nThe keys themselves are never returned, only their labels and usage information.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::ApiKey>),
	)
)]
async fn get_api_keys(
	auth: Auth,
	State(state_manager): State<state::Manager>,
) -> Result<Json<Vec<dto::ApiKey>>, APIError> {
	let keys = state_manager.list_api_keys(auth.get_username()).await?;
	Ok(Json(keys.into_iter().map(|k| k.into()).collect()))
}

#[utoipa::path(
	post,
	path = "/api_keys",
	tag = "User Management",
	description = "Creates an API key for the current user.\n\nAPI keys let third-party applications act as this user without knowing the password. They only work with the OpenSubsonic API, never with this API.\n\nThe key is returned **once**: the server only stores a hash of it, so it cannot be shown again.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::NewApiKey,
	responses(
		(status = 200, body = dto::CreatedApiKey),
	)
)]
async fn post_api_key(
	auth: Auth,
	State(state_manager): State<state::Manager>,
	Json(new_key): Json<dto::NewApiKey>,
) -> Result<Json<dto::CreatedApiKey>, APIError> {
	let label = new_key.label.trim();
	if label.is_empty() || label.chars().count() > MAX_API_KEY_LABEL_LENGTH {
		return Err(APIError::InvalidApiKeyLabel);
	}

	let existing = state_manager.list_api_keys(auth.get_username()).await?;
	if existing.len() >= MAX_API_KEYS_PER_USER {
		return Err(APIError::TooManyApiKeys);
	}

	let created = state_manager
		.create_api_key(auth.get_username(), label)
		.await?;
	Ok(Json(created.into()))
}

#[utoipa::path(
	delete,
	path = "/api_keys/{id}",
	tag = "User Management",
	description = "Revokes one of the current user's API keys. The key stops working immediately.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("id", example = "5d41402abc4b2a76")),
)]
async fn delete_api_key(
	auth: Auth,
	State(state_manager): State<state::Manager>,
	Path(id): Path<String>,
) -> Result<(), APIError> {
	if state_manager
		.revoke_api_key(auth.get_username(), &id)
		.await?
	{
		Ok(())
	} else {
		Err(APIError::ApiKeyNotFound)
	}
}

#[utoipa::path(
	put,
	path = "/user/{name}",
	tag = "User Management",
	description = "Amends an existing user account.\n\n`null` fields are left unchanged.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::UserUpdate,
	responses(
		(status = 200),
		(status = 404),
		(status = 409)
	)
)]
async fn put_user(
	admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
	Path(name): Path<String>,
	user_update: Json<dto::UserUpdate>,
) -> Result<(), APIError> {
	if let Some(auth) = &admin_rights.get_auth() {
		if auth.get_username() == name.as_str() && user_update.new_is_admin == Some(false) {
			return Err(APIError::OwnAdminPrivilegeRemoval);
		}
	}

	if let Some(password) = &user_update.new_password {
		config_manager.set_password(&name, password).await?;
	}

	if let Some(is_admin) = &user_update.new_is_admin {
		config_manager.set_is_admin(&name, *is_admin).await?;
	}

	Ok(())
}

#[utoipa::path(
	delete,
	path = "/user/{name}",
	tag = "User Management",
	description = "Deletes a user account.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200),
		(status = 404),
		(status = 409)
	)
)]
async fn delete_user(
	admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
	Path(name): Path<String>,
) -> Result<(), APIError> {
	if let Some(auth) = &admin_rights.get_auth() {
		if auth.get_username() == name.as_str() {
			return Err(APIError::DeletingOwnAccount);
		}
	}
	config_manager.delete_user(&name).await?;
	Ok(())
}

#[utoipa::path(
	post,
	path = "/trigger_index",	
	tag = "Configuration",
	description = "Starts a scan of the mount directories that contain music files. If a scan is already in progress, it will be interrupted.\n\nThe music collection will update after the scan is fully completed.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
)]
async fn post_trigger_index(
	_admin_rights: AdminRights,
	State(scanner): State<scanner::Scanner>,
) -> Result<(), APIError> {
	scanner.try_trigger_scan();
	Ok(())
}

#[utoipa::path(
	put,
	path = "/rename",
	tag = "Configuration",
	description = "Renames a music file on disk and updates the database accordingly.\n\nThe file stays in its directory. Playlists and OpenSubsonic IDs (stars, ratings, bookmarks) follow the file to its new name. A collection scan is triggered afterwards.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::RenameFileInput,
	responses(
		(status = 200, body = dto::RenameFileOutput),
		(status = 400),
		(status = 403),
		(status = 404),
		(status = 409),
	)
)]
async fn put_rename_file(
	_admin_rights: AdminRights,
	State(config_manager): State<config::Manager>,
	State(state_manager): State<state::Manager>,
	State(playlist_manager): State<playlist::Manager>,
	State(scanner): State<scanner::Scanner>,
	Json(input): Json<dto::RenameFileInput>,
) -> Result<Json<dto::RenameFileOutput>, APIError> {
	let new_name = input.new_name.trim();
	let is_valid_name = !new_name.is_empty()
		&& new_name != "."
		&& new_name != ".."
		&& !new_name.contains(['/', '\\', '\0']);
	if !is_valid_name {
		return Err(APIError::InvalidFileName);
	}

	// The mount point itself is not a file, so there must be a parent inside a mount.
	let virtual_parent = match input.path.parent() {
		Some(p) if !p.as_os_str().is_empty() => p.to_owned(),
		_ => return Err(APIError::NotAFile),
	};
	let new_virtual_path = virtual_parent.join(new_name);

	let old_real_path = config_manager.resolve_virtual_path(&input.path).await?;
	let new_real_path = config_manager
		.resolve_virtual_path(&new_virtual_path)
		.await?;

	let metadata = tokio::fs::symlink_metadata(&old_real_path)
		.await
		.map_err(|_| APIError::SongNotFound)?;
	if !metadata.is_file() {
		return Err(APIError::NotAFile);
	}
	if old_real_path == new_real_path {
		return Ok(Json(dto::RenameFileOutput { path: input.path }));
	}

	// Renaming over an existing file would silently destroy it. Case-only renames on
	// case-insensitive file systems look like a collision but are the same file.
	let collides = tokio::fs::try_exists(&new_real_path).await.unwrap_or(true)
		&& !same_file_ignoring_case(&old_real_path, &new_real_path);
	if collides {
		return Err(APIError::FileAlreadyExists);
	}

	tokio::fs::rename(&old_real_path, &new_real_path)
		.await
		.map_err(|e| APIError::Io(old_real_path.clone(), e))?;

	// The file is already renamed: keep going even if a step fails, the scan below will at
	// least bring the collection index back in line.
	let old_key = input.path.to_string_lossy().into_owned();
	let new_key = new_virtual_path.to_string_lossy().into_owned();
	let db_result: Result<(), APIError> = async {
		state_manager
			.rekey_id(state::ObjectKind::Song, &old_key, &new_key)
			.await?;
		playlist_manager
			.rename_song(input.path.clone(), new_virtual_path.clone())
			.await?;
		Ok(())
	}
	.await;
	scanner.try_trigger_scan();
	db_result?;

	Ok(Json(dto::RenameFileOutput {
		path: new_virtual_path,
	}))
}

#[utoipa::path(
	get,
	path = "/tag_issues",
	tag = "Configuration",
	description = "Lists songs whose tags were saved in another encoding but labelled as Latin-1. Text saved as UTF-8 (eg. `CafÃ©` instead of `Café`) is always detected. Text saved in a legacy codepage (eg. `»ÅÒÂ·Ò§` instead of `ปลายทาง`, Thai) is detected for the codepage given in `encoding`, or for every supported codepage with `auto`. The same bytes are often valid in several codepages: with `auto`, each plausible reading is listed, and one is suggested only when the file name confirms it or no other reading fits.\n\nThis only inspects the collection index: no file is read or modified.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(dto::TagIssuesParameters),
	responses(
		(status = 200, body = Vec<dto::TagIssue>),
		(status = 403),
	)
)]
async fn get_tag_issues(
	_admin_rights: AdminRights,
	State(index_manager): State<index::Manager>,
	Query(params): Query<dto::TagIssuesParameters>,
) -> Result<Json<Vec<dto::TagIssue>>, APIError> {
	let issues = tag_repair::scan(&index_manager, (&params).into()).await?;
	Ok(Json(issues.into_iter().map(Into::into).collect()))
}

const MAX_RETAG_FILES: usize = 1000;

#[utoipa::path(
	post,
	path = "/retag",
	tag = "Configuration",
	description = "Repairs tags that were saved in another encoding but labelled as Latin-1 (see `/tag_issues`), by rewriting them as Unicode. Only MP3 files are supported.\n\nEach file names the codepage to read it with (`auto` is not accepted here: pick a candidate from `/tag_issues`). The fixes are recomputed from each file, never taken from the request. With `dry_run` (the default) nothing is written. Otherwise each file is copied to a backup folder in the Polaris data directory before it is modified, and a collection scan is triggered afterwards.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::RetagInput,
	responses(
		(status = 200, body = Vec<dto::RetagResult>),
		(status = 400),
		(status = 403),
	)
)]
async fn post_retag(
	_admin_rights: AdminRights,
	State(tag_repair_manager): State<tag_repair::Manager>,
	State(scanner): State<scanner::Scanner>,
	Json(input): Json<dto::RetagInput>,
) -> Result<Json<Vec<dto::RetagResult>>, APIError> {
	if input.files.len() > MAX_RETAG_FILES {
		return Err(APIError::TooManyFiles(MAX_RETAG_FILES));
	}
	let files = input
		.files
		.into_iter()
		.map(|f| (f.path, f.encoding.map(Into::into)))
		.collect();
	let results = tag_repair_manager.repair(files, input.dry_run).await;
	if results
		.iter()
		.any(|r| r.status == tag_repair::RepairStatus::Fixed)
	{
		scanner.try_trigger_scan();
	}
	Ok(Json(results.into_iter().map(Into::into).collect()))
}

fn same_file_ignoring_case(a: &std::path::Path, b: &std::path::Path) -> bool {
	match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
		(Ok(a), Ok(b)) => a == b,
		_ => false,
	}
}

#[utoipa::path(
	get,
	path = "/index_status",
	tag = "Configuration",
	description = "Returns the current state of the collection scanning process.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = dto::IndexStatus),
	)
)]
async fn get_index_status(
	_admin_rights: AdminRights,
	State(scanner): State<scanner::Scanner>,
) -> Result<Json<dto::IndexStatus>, APIError> {
	Ok(Json(scanner.get_status().await.into()))
}

const SONG_LIST_CAPACITY: usize = 200;

async fn make_song_list(paths: Vec<PathBuf>, index_manager: &index::Manager) -> dto::SongList {
	let first_paths = paths.iter().take(SONG_LIST_CAPACITY).cloned().collect();
	let first_songs = index_manager
		.get_songs(first_paths)
		.await
		.into_iter()
		.filter_map(Result::ok)
		.map(dto::Song::from)
		.collect();
	dto::SongList { paths, first_songs }
}

#[utoipa::path(
	get,
	path = "/browse",
	tag = "File Browser",
	description = "Reads the content of the top-level directory in the music collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8)
	),
	responses(
		(status = 200, body = Vec<dto::BrowserEntry>),
	)
)]
async fn get_browse_root(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
) -> Result<Json<Vec<dto::BrowserEntry>>, APIError> {
	let entries = index_manager
		.browse(PathBuf::new())
		.await?
		.into_iter()
		.map(|f| f.into())
		.collect();
	Ok(Json(entries))
}

#[utoipa::path(
	get,
	path = "/browse/{*path}",
	tag = "File Browser",
	description = "Reads the content of a directory in the music collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
		("path", allow_reserved, example = "my_music/classical/beethoven"),
	),
	responses(
		(status = 200, body = Vec<dto::BrowserEntry>),
	)
)]
async fn get_browse(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
	Path(path): Path<PathBuf>,
) -> Result<Json<Vec<dto::BrowserEntry>>, APIError> {
	let entries = index_manager
		.browse(path)
		.await?
		.into_iter()
		.map(|f| f.into())
		.collect();
	Ok(Json(entries))
}

#[utoipa::path(
	get,
	path = "/flatten",
	tag = "File Browser",
	description = "Recursively lists all the songs in the music collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
	),
	responses(
		(status = 200, body = dto::SongList),
	)
)]
async fn get_flatten_root(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
) -> Result<Json<dto::SongList>, APIError> {
	let paths = index_manager.flatten(PathBuf::new()).await?;
	Ok(Json(make_song_list(paths, &index_manager).await))
}

#[utoipa::path(
	get,
	path = "/flatten/{*path}",
	tag = "File Browser",
	description = "Recursively lists all the songs within a directory of the music collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
		("path", allow_reserved, example = "my_music/classical/beethoven"),
	),
	responses(
		(status = 200, body = dto::SongList),
	)
)]
async fn get_flatten(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
	Path(path): Path<PathBuf>,
) -> Result<Json<dto::SongList>, APIError> {
	let paths = index_manager.flatten(path).await?;
	Ok(Json(make_song_list(paths, &index_manager).await))
}

#[utoipa::path(
	get,
	path = "/albums",
	tag = "Collection",
	description = "Lists all albums in the music collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::AlbumHeader>),
	)
)]
async fn get_albums(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
) -> Result<Json<Vec<dto::AlbumHeader>>, APIError> {
	let albums = index_manager
		.get_albums()
		.await
		.into_iter()
		.map(|a| a.into())
		.collect();
	Ok(Json(albums))
}

#[utoipa::path(
	get,
	path = "/artists",
	tag = "Collection",
	description = "Lists all artists in the music collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::ArtistHeader>),
	)
)]
async fn get_artists(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
) -> Result<Json<Vec<dto::ArtistHeader>>, APIError> {
	let artists = index_manager
		.get_artists()
		.await
		.into_iter()
		.map(|a| a.into())
		.collect();
	Ok(Json(artists))
}

#[utoipa::path(
	get,
	path = "/artist/{name}",
	tag = "Collection",
	description = "Returns detailed information about a single artist.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Claude Frank")),
	responses(
		(status = 200, body = dto::Artist),
	)
)]
async fn get_artist(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	Path(name): Path<String>,
) -> Result<Json<dto::Artist>, APIError> {
	let artist = index_manager.get_artist(name).await?.into();
	Ok(Json(artist))
}

#[utoipa::path(
	get,
	path = "/album/{name}/by/{artists}",
	tag = "Collection",
	description = "Returns detailed information about a single album.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("name", example = "The Piano Sonatas"),
		("artists", example = "Claude Frank", description = "Artists the album is attributed to, separated by unicode \\u{000C} characters."),
	),
	responses(
		(status = 200, body = dto::Album),
	)
)]
async fn get_album(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	Path((name, artists)): Path<(String, String)>,
) -> Result<Json<dto::Album>, APIError> {
	let artists = artists
		.split(API_ARRAY_SEPARATOR)
		.map(str::to_owned)
		.collect();
	let album = index_manager.get_album(artists, name).await?.into();
	Ok(Json(album))
}

#[utoipa::path(
	post, // post because of https://github.com/whatwg/fetch/issues/551
	path = "/songs",
	tag = "Collection",
	description = "Returns detailed information about specific songs.\n\nEven though it is a read operation, this endpoint uses the `POST` method in order to facilitate usage of a request body (which is not standard for `GET` requests).",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::GetSongsBulkInput,
	responses(
		(status = 200, body = dto::GetSongsBulkOutput),
	)
)]
async fn get_songs(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	songs: Json<dto::GetSongsBulkInput>,
) -> Result<Json<dto::GetSongsBulkOutput>, APIError> {
	let results = index_manager.get_songs(songs.0.paths.clone()).await;

	let mut output = dto::GetSongsBulkOutput::default();
	for (i, r) in results.into_iter().enumerate() {
		match r {
			Ok(s) => output.songs.push(s.into()),
			Err(_) => output.not_found.push(songs.0.paths[i].clone()),
		}
	}

	Ok(Json(output))
}

#[utoipa::path(
	get,
	path = "/albums/random",
	tag = "Collection",
	description = "Returns a random selection of albums from the collection.\n\nRe-using the same seed will return the same albums only as long as the collection does not change.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
		dto::GetRandomAlbumsParameters,
	),
	responses(
		(status = 200, body = Vec<dto::AlbumHeader>),
	)
)]
async fn get_random_albums(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
	Query(options): Query<dto::GetRandomAlbumsParameters>,
) -> Result<Json<Vec<dto::AlbumHeader>>, APIError> {
	let offset = options.offset.unwrap_or(0);
	let count = options.count.unwrap_or(20);
	let albums = index_manager
		.get_random_albums(options.seed, offset, count)
		.await?
		.into_iter()
		.map(|f| f.header.into())
		.collect();
	Ok(Json(albums))
}

#[utoipa::path(
	get,
	path = "/albums/recent",
	tag = "Collection",
	description = "Returns the albums most recently added to the collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
		dto::GetRecentAlbumsParameters
	),
	responses(
		(status = 200, body = Vec<dto::AlbumHeader>),
	)
)]
async fn get_recent_albums(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
	Query(options): Query<dto::GetRecentAlbumsParameters>,
) -> Result<Json<Vec<dto::AlbumHeader>>, APIError> {
	let offset = options.offset.unwrap_or(0);
	let count = options.count.unwrap_or(20);
	let albums = index_manager
		.get_recent_albums(offset, count)
		.await?
		.into_iter()
		.map(|f| f.header.into())
		.collect();
	Ok(Json(albums))
}

#[utoipa::path(
	get,
	path = "/genres",
	tag = "Collection",
	description = "Lists all music genres in the collection.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::GenreHeader>),
	)
)]
async fn get_genres(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
) -> Result<Json<Vec<dto::GenreHeader>>, APIError> {
	let genres = index_manager
		.get_genres()
		.await
		.into_iter()
		.map(|g| g.into())
		.collect();
	Ok(Json(genres))
}

#[utoipa::path(
	get,
	path = "/genre/{name}",
	tag = "Collection",
	description = "Returns detailed information about a music genre.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Classical")),
	responses(
		(status = 200, body = Vec<dto::Genre>),
	)
)]
async fn get_genre(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	Path(name): Path<String>,
) -> Result<Json<dto::Genre>, APIError> {
	let genre = index_manager.get_genre(name).await?.into();
	Ok(Json(genre))
}

#[utoipa::path(
	get,
	path = "/genre/{name}/albums",
	tag = "Collection",
	description = "Returns all albums associated with a music genre.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Classical")),
	responses(
		(status = 200, body = Vec<dto::AlbumHeader>),
	)
)]
async fn get_genre_albums(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	Path(name): Path<String>,
) -> Result<Json<Vec<dto::AlbumHeader>>, APIError> {
	let albums = index_manager
		.get_genre(name)
		.await?
		.albums
		.into_iter()
		.map(|a| a.into())
		.collect();
	Ok(Json(albums))
}

#[utoipa::path(
	get,
	path = "/genre/{name}/artists",
	tag = "Collection",
	description = "Returns all artists associated with a music genre.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Classical")),
	responses(
		(status = 200, body = Vec<dto::ArtistHeader>),
	)
)]
async fn get_genre_artists(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	Path(name): Path<String>,
) -> Result<Json<Vec<dto::ArtistHeader>>, APIError> {
	let artists = index_manager
		.get_genre(name)
		.await?
		.artists
		.into_iter()
		.map(|a| a.into())
		.collect();
	Ok(Json(artists))
}

#[utoipa::path(
	get,
	path = "/genre/{name}/songs",
	tag = "Collection",
	description = "Returns all songs associated with a music genre.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Classical")),
	responses(
		(status = 200, body = dto::SongList),
	)
)]
async fn get_genre_songs(
	_auth: Auth,
	State(index_manager): State<index::Manager>,
	Path(name): Path<String>,
) -> Result<Json<dto::SongList>, APIError> {
	let songs = index_manager.get_genre(name).await?.songs;
	let song_list = dto::SongList {
		paths: songs.iter().map(|s| s.virtual_path.clone()).collect(),
		first_songs: songs
			.into_iter()
			.take(SONG_LIST_CAPACITY)
			.map(|s| s.into())
			.collect(),
	};
	Ok(Json(song_list))
}

#[utoipa::path(
	get,
	path = "/search/{*query}",
	tag = "Collection",
	description = "Returns songs matching a search query. The query syntax is documented in the search section of the Polaris web UI.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
		("query", allow_reserved, example = "sonata && moonlight"),
	),
	responses(
		(status = 200, body = dto::SongList),
	)
)]
async fn get_search(
	_auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
	Path(query): Path<String>,
) -> Result<Json<dto::SongList>, APIError> {
	let paths = index_manager.search(query).await?;
	Ok(Json(make_song_list(paths, &index_manager).await))
}

#[utoipa::path(
	get,
	path = "/playlists",
	tag = "Playlists",
	description = "Lists playlists owned by the current user.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::PlaylistHeader>),
	)
)]
async fn get_playlists(
	auth: Auth,
	State(playlist_manager): State<playlist::Manager>,
) -> Result<Json<Vec<dto::PlaylistHeader>>, APIError> {
	let playlists = playlist_manager.list_playlists(auth.get_username()).await?;
	let playlists = playlists.into_iter().map(|p| p.into()).collect();

	Ok(Json(playlists))
}

#[utoipa::path(
	put,
	path = "/playlist/{name}",
	tag = "Playlists",
	description = "Creates or updates a playlist for the current user.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Chill Jazz")),
	request_body = dto::SavePlaylistInput,
)]
async fn put_playlist(
	auth: Auth,
	State(playlist_manager): State<playlist::Manager>,
	Path(name): Path<String>,
	playlist: Json<dto::SavePlaylistInput>,
) -> Result<(), APIError> {
	playlist_manager
		.save_playlist(&name, auth.get_username(), playlist.tracks.clone())
		.await?;
	Ok(())
}

#[utoipa::path(
	get,
	path = "/playlist/{name}",
	tag = "Playlists",
	description = "Retrieves a playlist owned by the current user.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("Accept-Version" = Option<i32>, Header, minimum = 7, maximum = 8),
		("name", example = "Chill Jazz"),
	),
	responses(
		(status = 200, body = dto::Playlist),
	)
)]
async fn get_playlist(
	auth: Auth,
	_api_version: APIMajorVersion,
	State(index_manager): State<index::Manager>,
	State(playlist_manager): State<playlist::Manager>,
	Path(name): Path<String>,
) -> Result<Json<dto::Playlist>, APIError> {
	let playlist = playlist_manager
		.read_playlist(&name, auth.get_username())
		.await?;
	let songs = make_song_list(playlist.songs, &index_manager).await;
	Ok(Json(dto::Playlist {
		header: playlist.header.into(),
		songs,
	}))
}

#[utoipa::path(
	delete,
	path = "/playlist/{name}",
	tag = "Playlists",
	description = "Deletes a playlist owned by the current user.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("name", example = "Chill Jazz")),
)]
async fn delete_playlist(
	auth: Auth,
	State(playlist_manager): State<playlist::Manager>,
	Path(name): Path<String>,
) -> Result<(), APIError> {
	playlist_manager
		.delete_playlist(&name, auth.get_username())
		.await?;
	Ok(())
}

#[utoipa::path(
	get,
	path = "/playlists/export",
	tag = "Playlists",
	description = "Export playlists as a zip archive of m3u8 files, with the length and name of each song (#EXTINF) for other players.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
)]
async fn export_playlists(
	auth: Auth,
	State(playlist_manager): State<playlist::Manager>,
) -> Result<(HeaderMap, Vec<u8>), APIError> {
	let user = auth.get_username();
	let body = playlist_manager.export_playlists(user).await?;

	let suffix = user
		.chars()
		.map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
		.collect::<String>();

	let filename = format!("polaris-playlists-{suffix}.zip");

	let headers = HeaderMap::from_iter([(
		header::CONTENT_DISPOSITION,
		format!(r#"attachment; filename="{filename}""#)
			.parse()
			.unwrap(),
	)]);

	Ok((headers, body))
}

#[utoipa::path(
	put,
	path = "/playlists/import",
	tag = "Playlists",
	description = "Import playlists from files. Each file can be an m3u8 playlist or a zip archive containing one or more m3u8 playlists.\n\nSongs are found by their path on this server. Paths that do not exist here (another computer's folders, relative paths) are matched against the library by their last folder and file name, when that is unambiguous. Entries that match nothing are skipped, and reported in the response.",
	request_body(content_type = "multipart/form-data", description = "Playlist files"),
	responses((status = OK, body = Vec<dto::ImportedPlaylist>)),
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
)]
async fn import_playlists(
	auth: Auth,
	State(playlist_manager): State<playlist::Manager>,
	mut multipart: Multipart,
) -> Result<Json<Vec<dto::ImportedPlaylist>>, APIError> {
	let multipart_error =
		|e: MultipartError| APIError::MultipartError(e.body_text(), e.status().as_u16());

	let mut files = HashMap::new();
	while let Some(field) = multipart.next_field().await.map_err(multipart_error)? {
		let name = match field.name() {
			Some(n) => n.to_string(),
			None => continue,
		};
		let data = field.bytes().await.map_err(multipart_error)?.to_vec();
		files.insert(name.to_string(), data);
	}

	let imported = playlist_manager
		.import_playlists(auth.get_username(), files)
		.await?;

	Ok(Json(imported.into_iter().map(Into::into).collect()))
}

async fn is_admin(config_manager: &config::Manager, auth: &Auth) -> Result<bool, APIError> {
	Ok(config_manager
		.get_user(auth.get_username())
		.await?
		.is_admin())
}

#[utoipa::path(
	get,
	path = "/cast/devices",
	tag = "Chromecast",
	description = "Lists the Chromecast devices Polaris can play on.\n\nThe server looks for devices on the network starting from the first call, so a device may take a few seconds to show up.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::CastDevice>),
		(status = 404, description = "Chromecast support is turned off"),
	),
)]
async fn get_cast_devices(
	_auth: Auth,
	State(cast_manager): State<cast::Manager>,
) -> Result<Json<Vec<dto::CastDevice>>, APIError> {
	let devices = cast_manager.devices().await?;
	Ok(Json(devices.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
	get,
	path = "/cast/sessions",
	tag = "Chromecast",
	description = "Lists what is being cast. Users see their own casts, administrators see all of them.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	responses(
		(status = 200, body = Vec<dto::CastSession>),
		(status = 404, description = "Chromecast support is turned off"),
	),
)]
async fn get_cast_sessions(
	auth: Auth,
	State(config_manager): State<config::Manager>,
	State(cast_manager): State<cast::Manager>,
) -> Result<Json<Vec<dto::CastSession>>, APIError> {
	if !config_manager.get_chromecast_enabled().await {
		return Err(APIError::CastDisabled);
	}
	let admin = is_admin(&config_manager, &auth).await?;
	let sessions = cast_manager.sessions(auth.get_username(), admin);
	Ok(Json(sessions.into_iter().map(Into::into).collect()))
}

#[utoipa::path(
	post,
	path = "/cast/sessions",
	tag = "Chromecast",
	description = "Plays songs on a Chromecast device, replacing what it was playing.\n\nThe device is reached in the background, so the session is usually `Connecting` in the answer. Poll the session to follow it. Songs the device cannot play (for example `ape`, `mpc`, `aiff` and `mka` files) are left out and listed in `skipped`.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	request_body = dto::StartCastInput,
	responses(
		(status = 200, body = dto::StartCastOutput),
		(status = 400, description = "Nothing can be played, or too many songs"),
		(status = 404, description = "Chromecast support is turned off, or unknown device"),
		(status = 409, description = "The device is being used by someone else"),
	),
)]
async fn post_cast_session(
	auth: Auth,
	State(config_manager): State<config::Manager>,
	State(cast_manager): State<cast::Manager>,
	Json(input): Json<dto::StartCastInput>,
) -> Result<Json<dto::StartCastOutput>, APIError> {
	let position = input.position.unwrap_or(0.0);
	if !position.is_finite() || position < 0.0 {
		return Err(APIError::InvalidCastCommand("position must be 0 or more"));
	}

	let admin = is_admin(&config_manager, &auth).await?;
	let started = cast_manager
		.start(
			auth.get_username(),
			admin,
			&input.device_id,
			input.paths,
			input.index.unwrap_or(0),
			position,
		)
		.await?;

	Ok(Json(dto::StartCastOutput {
		session: started.session.into(),
		skipped: started
			.skipped
			.into_iter()
			.map(|(path, reason)| dto::SkippedCastSong {
				path,
				reason: reason.to_owned(),
			})
			.collect(),
	}))
}

#[utoipa::path(
	get,
	path = "/cast/sessions/{device_id}",
	tag = "Chromecast",
	description = "Returns what a device is playing. A cast that just ended stays visible for two minutes, with `ended` set and the reason in `error` if it failed.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("device_id" = String, Path, description = "Identifier of the device")),
	responses(
		(status = 200, body = dto::CastSession),
		(status = 403, description = "The cast belongs to another user"),
		(status = 404, description = "Nothing is being cast to this device"),
	),
)]
async fn get_cast_session(
	auth: Auth,
	State(config_manager): State<config::Manager>,
	State(cast_manager): State<cast::Manager>,
	Path(device_id): Path<String>,
) -> Result<Json<dto::CastSession>, APIError> {
	if !config_manager.get_chromecast_enabled().await {
		return Err(APIError::CastDisabled);
	}
	let admin = is_admin(&config_manager, &auth).await?;
	let session = cast_manager.session(auth.get_username(), admin, &device_id)?;
	Ok(Json(session.into()))
}

#[utoipa::path(
	delete,
	path = "/cast/sessions/{device_id}",
	tag = "Chromecast",
	description = "Stops playing on a device.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("device_id" = String, Path, description = "Identifier of the device")),
	responses(
		(status = 200),
		(status = 403, description = "The cast belongs to another user"),
		(status = 404, description = "Nothing is being cast to this device"),
	),
)]
async fn delete_cast_session(
	auth: Auth,
	State(config_manager): State<config::Manager>,
	State(cast_manager): State<cast::Manager>,
	Path(device_id): Path<String>,
) -> Result<(), APIError> {
	let admin = is_admin(&config_manager, &auth).await?;
	cast_manager.stop(auth.get_username(), admin, &device_id)?;
	Ok(())
}

#[utoipa::path(
	post,
	path = "/cast/sessions/{device_id}/control",
	tag = "Chromecast",
	description = "Plays, pauses, seeks, changes song or volume on a device.\n\nThe command is sent to the device in the background. Read the session to see its effect.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("device_id" = String, Path, description = "Identifier of the device")),
	request_body = dto::CastControlInput,
	responses(
		(status = 200),
		(status = 400, description = "A parameter required by the action is missing or invalid"),
		(status = 403, description = "The cast belongs to another user"),
		(status = 404, description = "Nothing is being cast to this device"),
	),
)]
async fn post_cast_control(
	auth: Auth,
	State(config_manager): State<config::Manager>,
	State(cast_manager): State<cast::Manager>,
	Path(device_id): Path<String>,
	Json(input): Json<dto::CastControlInput>,
) -> Result<(), APIError> {
	use dto::CastAction::*;

	let finite = |v: Option<f64>, what: &'static str| {
		v.filter(|v| v.is_finite())
			.ok_or(APIError::InvalidCastCommand(what))
	};

	let command = match input.action {
		Play => cast::Command::Play,
		Pause => cast::Command::Pause,
		Next => cast::Command::Next,
		Previous => cast::Command::Previous,
		Jump => cast::Command::Jump(
			input
				.index
				.ok_or(APIError::InvalidCastCommand("jump needs an index"))?,
		),
		Seek => {
			let seconds = finite(input.seconds, "seek needs seconds")?;
			if seconds < 0.0 {
				return Err(APIError::InvalidCastCommand("seconds must be 0 or more"));
			}
			cast::Command::Seek(seconds)
		}
		Volume => {
			let level = finite(input.level, "volume needs a level")?;
			if !(0.0..=1.0).contains(&level) {
				return Err(APIError::InvalidCastCommand(
					"level must be between 0 and 1",
				));
			}
			cast::Command::Volume(level)
		}
		Mute => cast::Command::Mute(
			input
				.muted
				.ok_or(APIError::InvalidCastCommand("mute needs muted"))?,
		),
	};

	let admin = is_admin(&config_manager, &auth).await?;
	cast_manager.control(auth.get_username(), admin, &device_id, command)?;
	Ok(())
}

#[utoipa::path(
	get,
	path = "/audio/{*path}",
	tag = "Media",
	description = "Serves a music file.\n\nThis endpoint supports HTTP range requests to facilitate streaming.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("path", allow_reserved, example = "my_music/beethoven/moonlight_sonata.mp3")),
	responses(
		(status = 206, body = [u8]),
		(status = 200, body = [u8]),
	)
)]
async fn get_audio(
	_auth: Auth,
	State(config_manager): State<config::Manager>,
	Path(path): Path<PathBuf>,
	range: Option<TypedHeader<Range>>,
) -> Result<impl IntoResponse, APIError> {
	let audio_path = config_manager.resolve_virtual_path(&path).await?;

	let Ok(file) = tokio::fs::File::open(audio_path).await else {
		return Err(APIError::AudioFileIO);
	};

	let Ok(body) = KnownSize::file(file).await else {
		return Err(APIError::AudioFileIO);
	};

	let range = range.map(|TypedHeader(r)| r);
	Ok(Ranged::new(range, body))
}

#[utoipa::path(
	get,
	path = "/peaks/{*path}",
	tag = "Media",
	description = "Returns loudness values regularly sampled throughout the specified song.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(("path", allow_reserved, example = "my_music/beethoven/moonlight_sonata.mp3")),
	responses(
		(status = 200, body = [u8]),
	)
)]
async fn get_peaks(
	_auth: Auth,
	State(config_manager): State<config::Manager>,
	State(peaks_manager): State<peaks::Manager>,
	Path(path): Path<PathBuf>,
) -> Result<dto::Peaks, APIError> {
	let audio_path = config_manager.resolve_virtual_path(&path).await?;
	let peaks = peaks_manager.get_peaks(&audio_path).await?;
	Ok(peaks.interleaved)
}

#[utoipa::path(
	get,
	path = "/thumbnail/{*path}",
	tag = "Media",
	description = "Serves an image file. Valid paths can be obtained from the `.artwork` field of `Song`, `Album` and `AlbumHeader` models.\n\nThis endpoint supports HTTP range requests to facilitate streaming.",
	security(
		("auth_token" = []),
		("auth_query_param" = []),
	),
	params(
		("path", allow_reserved, example = "my_music/beethoven/sonatas.jpg"),
		dto::ThumbnailOptions
	),
	responses(
		(status = 206, body = [u8]),
		(status = 200, body = [u8]),
	)
)]
async fn get_thumbnail(
	_auth: Auth,
	State(config_manager): State<config::Manager>,
	State(thumbnails_manager): State<thumbnail::Manager>,
	Path(path): Path<PathBuf>,
	Query(options_input): Query<dto::ThumbnailOptions>,
	range: Option<TypedHeader<Range>>,
) -> Result<impl IntoResponse, APIError> {
	let options = thumbnail::Options::from(options_input);
	let image_path = config_manager.resolve_virtual_path(&path).await?;

	let thumbnail_path = thumbnails_manager
		.get_thumbnail(&image_path, &options)
		.await?;

	let Ok(file) = tokio::fs::File::open(thumbnail_path).await else {
		return Err(APIError::ThumbnailFileIO);
	};

	let Ok(body) = KnownSize::file(file).await else {
		return Err(APIError::ThumbnailFileIO);
	};

	let range = range.map(|TypedHeader(r)| r);
	Ok(Ranged::new(range, body))
}
