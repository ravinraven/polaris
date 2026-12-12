use log::info;
use std::thread;
use std::time;

pub fn run(_port: u16) {
	info!("Starting up UI (headless)");
	loop {
		thread::sleep(time::Duration::from_secs(10));
	}
}
