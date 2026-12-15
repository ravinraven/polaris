use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::server::error::APIError;

impl IntoResponse for APIError {
	fn into_response(self) -> Response {
		let message = self.to_string();
		let status_code = match self {
			APIError::MissingAPIVersionHeader => StatusCode::BAD_REQUEST,
			APIError::InvalidAPIVersionHeader => StatusCode::BAD_REQUEST,
			APIError::APIVersionHeaderParse => StatusCode::BAD_REQUEST,
			APIError::UnsupportedAPIVersion => StatusCode::NOT_ACCEPTABLE,
			APIError::AuthorizationTokenEncoding => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::AdminPermissionRequired => StatusCode::FORBIDDEN,
			APIError::AudioFileIO => StatusCode::NOT_FOUND,
			APIError::AuthenticationRequired => StatusCode::UNAUTHORIZED,
			APIError::BrancaTokenEncoding => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::DDNSUpdateRejected(s) => {
				StatusCode::from_u16(s).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
			}
			APIError::DDNSUpdate(_) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::NativeDatabase(_) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::DeletingOwnAccount => StatusCode::CONFLICT,
			APIError::DirectoryNotFound(_) => StatusCode::NOT_FOUND,
			APIError::DuplicateUsername => StatusCode::CONFLICT,
			APIError::ArtistNotFound => StatusCode::NOT_FOUND,
			APIError::CastDisabled => StatusCode::NOT_FOUND,
			APIError::CastDeviceNotFound => StatusCode::NOT_FOUND,
			APIError::CastDeviceBusy(_) => StatusCode::CONFLICT,
			APIError::CastSessionNotFound => StatusCode::NOT_FOUND,
			APIError::CastPermissionDenied => StatusCode::FORBIDDEN,
			APIError::CastNothingToPlay => StatusCode::BAD_REQUEST,
			APIError::CastQueueTooLong(_) => StatusCode::BAD_REQUEST,
			APIError::CastServerUnreachable => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::CastDeviceUnavailable(_) => StatusCode::BAD_GATEWAY,
			APIError::InvalidCastCommand(_) => StatusCode::BAD_REQUEST,
			APIError::AlbumNotFound => StatusCode::NOT_FOUND,
			APIError::GenreNotFound => StatusCode::NOT_FOUND,
			APIError::SongNotFound => StatusCode::NOT_FOUND,
			APIError::EmbeddedArtworkNotFound => StatusCode::NOT_FOUND,
			APIError::EmptyPassword => StatusCode::BAD_REQUEST,
			APIError::EmptyUsername => StatusCode::BAD_REQUEST,
			APIError::IncorrectCredentials => StatusCode::UNAUTHORIZED,
			APIError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::ApiKeyNotFound => StatusCode::NOT_FOUND,
			APIError::InvalidApiKeyLabel => StatusCode::BAD_REQUEST,
			APIError::TooManyApiKeys => StatusCode::BAD_REQUEST,
			APIError::InvalidAlbumArtPattern => StatusCode::BAD_REQUEST,
			APIError::InvalidDDNSURL => StatusCode::BAD_REQUEST,
			APIError::Io(_, _) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::MultipartError(_, s) => {
				StatusCode::from_u16(s).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
			}
			APIError::OwnAdminPrivilegeRemoval => StatusCode::CONFLICT,
			APIError::PasswordHashing => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::InvalidFileName => StatusCode::BAD_REQUEST,
			APIError::FileAlreadyExists => StatusCode::CONFLICT,
			APIError::NotAFile => StatusCode::BAD_REQUEST,
			APIError::TooManyFiles(_) => StatusCode::BAD_REQUEST,
			APIError::PlaylistNotFound => StatusCode::NOT_FOUND,
			APIError::PlaylistExportError => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::PlaylistImportError => StatusCode::BAD_REQUEST,
			APIError::InvalidPlaylistTextEncoding(_) => StatusCode::BAD_REQUEST,
			APIError::SearchQueryParse => StatusCode::BAD_REQUEST,
			APIError::ThumbnailFlacDecoding(_, _) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::ThumbnailFileIO => StatusCode::NOT_FOUND,
			APIError::ThumbnailId3Decoding(_, _) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::ThumbnailImageDecoding(_, _) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::ThumbnailMp4Decoding(_, _) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::UnsupportedThumbnailFormat(_) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::AudioEmpty(_) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::AudioDecoding(_) => StatusCode::INTERNAL_SERVER_ERROR,
			APIError::UserNotFound => StatusCode::NOT_FOUND,
			APIError::InvalidVirtualPath(_) => StatusCode::BAD_REQUEST,
			APIError::VirtualPathNotMounted(_) => StatusCode::NOT_FOUND,
			APIError::RealPathNotMounted(_) => StatusCode::NOT_FOUND,
		};

		(status_code, message).into_response()
	}
}
