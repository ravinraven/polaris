//! The links a Chromecast device uses to fetch songs and cover art.
//!
//! Devices cannot send credentials, so these are not behind the usual authentication. Instead,
//! each cast session has a random token in the `t` parameter of the links it hands to the device.
//! It only gives access to the songs of that session, and stops working once the session is over.

use axum::{
	extract::{Path, Query, State},
	response::{IntoResponse, Response},
	routing::get,
	Router,
};
use axum_extra::{headers::Range, TypedHeader};
use axum_range::{KnownSize, Ranged};
use http::{header, HeaderValue};
use serde::Deserialize;

use crate::{
	app::{cast, thumbnail, App},
	server::error::APIError,
};

pub fn router() -> Router<App> {
	Router::new()
		.route("/audio/{index}", get(get_audio))
		.route("/art/{index}", get(get_art))
}

#[derive(Deserialize)]
struct TokenQuery {
	t: String,
}

async fn serve(
	path: &std::path::Path,
	content_type: &str,
	range: Option<TypedHeader<Range>>,
) -> Result<Response, APIError> {
	let file = tokio::fs::File::open(path)
		.await
		.map_err(|_| APIError::AudioFileIO)?;
	let body = KnownSize::file(file)
		.await
		.map_err(|_| APIError::AudioFileIO)?;

	let mut response = Ranged::new(range.map(|TypedHeader(r)| r), body).into_response();
	let headers = response.headers_mut();
	headers.insert(
		header::CONTENT_TYPE,
		HeaderValue::from_str(content_type)
			.unwrap_or(HeaderValue::from_static("application/octet-stream")),
	);
	// The receiver page may fetch these from another origin. Nothing here relies on cookies.
	headers.insert(
		header::ACCESS_CONTROL_ALLOW_ORIGIN,
		HeaderValue::from_static("*"),
	);
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	Ok(response)
}

async fn get_audio(
	State(cast_manager): State<cast::Manager>,
	Path(index): Path<usize>,
	Query(query): Query<TokenQuery>,
	range: Option<TypedHeader<Range>>,
) -> Result<Response, APIError> {
	let song = cast_manager
		.song_for_token(&query.t, index)
		.ok_or(APIError::CastSessionNotFound)?;
	serve(&song.real_path, song.content_type, range).await
}

async fn get_art(
	State(cast_manager): State<cast::Manager>,
	State(thumbnail_manager): State<thumbnail::Manager>,
	Path(index): Path<usize>,
	Query(query): Query<TokenQuery>,
	range: Option<TypedHeader<Range>>,
) -> Result<Response, APIError> {
	let song = cast_manager
		.song_for_token(&query.t, index)
		.ok_or(APIError::CastSessionNotFound)?;
	let artwork = song.artwork_path.ok_or(APIError::ThumbnailFileIO)?;
	let thumbnail_path = thumbnail_manager
		.get_thumbnail(&artwork, &thumbnail::Options::default())
		.await?;
	serve(&thumbnail_path, "image/jpeg", range).await
}
