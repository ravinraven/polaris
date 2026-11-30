//! The connection to a Cast device: TLS on port 8009 (plain TCP in tests).

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use std::sync::Arc;

use rustls::{
	client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
	crypto::{ring, WebPkiSupportedAlgorithms},
	pki_types::{CertificateDer, ServerName, UnixTime},
	ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

pub enum Connection {
	Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
	/// Only for tests, real devices always use TLS.
	Plain(TcpStream),
}

impl Connection {
	pub fn open(address: SocketAddr, secure: bool) -> io::Result<Self> {
		let tcp = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
		tcp.set_nodelay(true)?;
		tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;

		if !secure {
			return Ok(Self::Plain(tcp));
		}

		let name = ServerName::IpAddress(address.ip().into());
		let connection = ClientConnection::new(tls_config(), name)
			.map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
		Ok(Self::Tls(Box::new(StreamOwned::new(connection, tcp))))
	}

	pub fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
		match self {
			Self::Tls(s) => s.get_ref().set_read_timeout(Some(timeout)),
			Self::Plain(s) => s.set_read_timeout(Some(timeout)),
		}
	}
}

impl Read for Connection {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		match self {
			Self::Tls(s) => s.read(buf),
			Self::Plain(s) => s.read(buf),
		}
	}
}

impl Write for Connection {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		match self {
			Self::Tls(s) => s.write(buf),
			Self::Plain(s) => s.write(buf),
		}
	}

	fn flush(&mut self) -> io::Result<()> {
		match self {
			Self::Tls(s) => s.flush(),
			Self::Plain(s) => s.flush(),
		}
	}
}

fn tls_config() -> Arc<ClientConfig> {
	let provider = Arc::new(ring::default_provider());
	let verifier = Arc::new(AnyDevice {
		algorithms: provider.signature_verification_algorithms,
	});
	let config = ClientConfig::builder_with_provider(provider)
		.with_safe_default_protocol_versions()
		.expect("the ring provider supports the default protocol versions")
		.dangerous()
		.with_custom_certificate_verifier(verifier)
		.with_no_client_auth();
	Arc::new(config)
}

/// Cast devices present a certificate issued by a private Google authority, and it does not name
/// the address the device is reached at, so it cannot be checked like a website's.
/// Devices are only ever contacted on the local network, and nothing secret is sent to them: the
/// stream links carry a token that only works for the current cast session.
#[derive(Debug)]
struct AnyDevice {
	algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for AnyDevice {
	fn verify_server_cert(
		&self,
		_end_entity: &CertificateDer<'_>,
		_intermediates: &[CertificateDer<'_>],
		_server_name: &ServerName<'_>,
		_ocsp_response: &[u8],
		_now: UnixTime,
	) -> Result<ServerCertVerified, rustls::Error> {
		Ok(ServerCertVerified::assertion())
	}

	fn verify_tls12_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, rustls::Error> {
		rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
	}

	fn verify_tls13_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, rustls::Error> {
		rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
	}

	fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
		self.algorithms.supported_schemes()
	}
}
