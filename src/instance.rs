//! Windows only: Polaris starts with Windows, and the shortcuts start it again. A second copy
//! cannot open the database of the first one, so it hands over to it instead: it opens the web
//! interface of the copy that is running and exits.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

const ERROR_SHARING_VIOLATION: i32 = 32;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub enum Instance {
	/// This is the only copy. The lock is held for as long as the file is alive, and Windows
	/// lets go of it when the process ends, however it ends.
	First(File),
	AlreadyRunning,
}

pub fn acquire(data_dir: &Path) -> io::Result<Instance> {
	fs::create_dir_all(data_dir)?;
	let lock = OpenOptions::new()
		.write(true)
		.create(true)
		.share_mode(0) // Nobody else can open it while we have it
		.open(data_dir.join("polaris.lock"));
	match lock {
		Ok(file) => Ok(Instance::First(file)),
		Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => Ok(Instance::AlreadyRunning),
		Err(e) => Err(e),
	}
}

pub fn open_in_browser(port: u16) -> io::Result<()> {
	let url = format!("http://localhost:{port}");
	Command::new("rundll32")
		.args(["url.dll,FileProtocolHandler", &url])
		.creation_flags(CREATE_NO_WINDOW)
		.spawn()
		.map(|_| ())
}
