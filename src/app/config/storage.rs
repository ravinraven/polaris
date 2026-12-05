use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct User {
	pub name: String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub admin: Option<bool>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub initial_password: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub hashed_password: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct MountDir {
	pub source: PathBuf,
	pub name: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Config {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub album_art_pattern: Option<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub mount_dirs: Vec<MountDir>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub ddns_update_url: Option<String>,
	/// Whether the OpenSubsonic API (`/rest`) is served. Off unless set to true.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub opensubsonic_enabled: Option<bool>,
	/// Whether Polaris can play on Chromecast devices. Off unless set to true.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub chromecast_enabled: Option<bool>,
	/// Chromecast devices to offer even when they cannot be found automatically, written
	/// `address`, `address:port` or `name=address[:port]`.
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub chromecast_devices: Vec<String>,
	/// The address (for example `http://192.168.1.10:5050`) Chromecast devices use to reach this
	/// server, when it cannot be worked out automatically.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub chromecast_base_url: Option<String>,
	#[serde(default, skip_serializing_if = "Vec::is_empty")]
	pub users: Vec<User>,
}
