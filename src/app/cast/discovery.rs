//! Finding Cast devices on the local network with mDNS (`_googlecast._tcp`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use log::{debug, warn};
use mdns_sd::{ServiceDaemon, ServiceEvent};

use super::Device;

const SERVICE_TYPE: &str = "_googlecast._tcp.local.";

pub struct Discovery {
	daemon: ServiceDaemon,
	devices: Arc<Mutex<HashMap<String, Found>>>,
}

struct Found {
	/// The mDNS instance this device was announced as, to forget it when it goes away.
	instance: String,
	device: Device,
}

impl Discovery {
	pub fn start() -> Result<Self, mdns_sd::Error> {
		let daemon = ServiceDaemon::new()?;
		let events = daemon.browse(SERVICE_TYPE)?;
		let devices: Arc<Mutex<HashMap<String, Found>>> = Default::default();

		std::thread::Builder::new()
			.name("cast-discovery".to_owned())
			.spawn({
				let devices = devices.clone();
				move || {
					// Ends when the daemon is shut down and the channel closes.
					while let Ok(event) = events.recv() {
						match event {
							ServiceEvent::ServiceResolved(service) => {
								let property = |key| {
									service
										.get_property_val_str(key)
										.filter(|v| !v.is_empty())
										.map(str::to_owned)
								};
								let addresses: Vec<IpAddr> = service
									.get_addresses()
									.iter()
									.map(|a| a.to_ip_addr())
									.collect();
								// IPv4 first: link-local IPv6 addresses need a scope to connect to.
								let Some(address) = addresses
									.iter()
									.find(|a| a.is_ipv4())
									.or(addresses.first())
									.copied()
								else {
									continue;
								};
								let Some(id) = property("id") else {
									debug!(
										"Ignoring Cast service without an id: {}",
										service.fullname
									);
									continue;
								};
								let name = property("fn")
									.unwrap_or_else(|| service.get_fullname().to_owned());
								debug!("Found Cast device {name} at {address}");
								let device = Device {
									id: id.clone(),
									name,
									model: property("md"),
									address: SocketAddr::new(address, service.get_port()),
									configured: false,
								};
								devices.lock().unwrap().insert(
									id,
									Found {
										instance: service.fullname.clone(),
										device,
									},
								);
							}
							ServiceEvent::ServiceRemoved(_, instance) => {
								devices
									.lock()
									.unwrap()
									.retain(|_, f| f.instance != instance);
							}
							_ => (),
						}
					}
				}
			})
			.map_err(|e| mdns_sd::Error::Msg(e.to_string()))?;

		Ok(Self { daemon, devices })
	}

	pub fn devices(&self) -> Vec<Device> {
		self.devices
			.lock()
			.unwrap()
			.values()
			.map(|f| f.device.clone())
			.collect()
	}
}

impl Drop for Discovery {
	fn drop(&mut self) {
		if let Err(e) = self.daemon.shutdown() {
			warn!("Could not stop Cast device discovery: {e}");
		}
	}
}

#[cfg(test)]
mod test {
	use std::time::{Duration, Instant};

	use mdns_sd::{ServiceDaemon, ServiceInfo};

	use super::*;

	/// Announces a device the way a Cast device does, and checks that it is found. This sends
	/// multicast packets, so it is skipped by default: run it with `cargo test -- --ignored`.
	#[test]
	#[ignore = "needs multicast networking"]
	fn finds_devices_announced_on_the_network() {
		let announcer = ServiceDaemon::new().unwrap();
		let properties = [
			("id", "0123456789abcdef0123456789abcdef"),
			("fn", "Living Room"),
			("md", "Chromecast Audio"),
		];
		let service = ServiceInfo::new(
			SERVICE_TYPE,
			"Chromecast-0123456789abcdef",
			"polaris-test-device.local.",
			"",
			8009,
			&properties[..],
		)
		.unwrap()
		.enable_addr_auto();
		announcer.register(service).unwrap();

		let discovery = Discovery::start().unwrap();
		let started = Instant::now();
		let device = loop {
			if let Some(device) = discovery
				.devices()
				.into_iter()
				.find(|d| d.id == "0123456789abcdef0123456789abcdef")
			{
				break device;
			}
			assert!(
				started.elapsed() < Duration::from_secs(20),
				"the device was not found"
			);
			std::thread::sleep(Duration::from_millis(100));
		};

		assert_eq!(device.name, "Living Room");
		assert_eq!(device.model.as_deref(), Some("Chromecast Audio"));
		assert_eq!(device.address.port(), 8009);
		assert!(!device.configured);
		let _ = announcer.shutdown();
	}
}
