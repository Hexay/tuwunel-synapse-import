//! TLS to PostgreSQL with rustls, verifying the server as libpq's `sslmode`
//! asks (see `conninfo.rs`).

use std::{
	io,
	pin::Pin,
	sync::Arc,
	task::{Context, Poll},
};

use futures::future::BoxFuture;
use rustls::{
	CertificateError, ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore,
	SignatureScheme,
	client::{
		WebPkiServerVerifier,
		danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
	},
	crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
	pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_rustls::{TlsConnector, client};
use tuwunel_core::{Result, err};

use super::{
	binding, client_cert,
	conninfo::{Roots, Tls, Verify},
};

#[derive(Clone)]
pub(super) struct MakeRustls(Arc<ClientConfig>);

impl MakeRustls {
	pub(super) fn new(tls: &Tls) -> Result<Self> {
		let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
		let verifier: Arc<dyn ServerCertVerifier> = match &tls.verify {
			| Verify::Nothing => Arc::new(NoIdentity(provider.clone())),
			| Verify::Chain(roots) => Arc::new(AnyName(verifier(roots, &provider)?)),
			| Verify::Full(roots) => verifier(roots, &provider)?,
		};

		let builder = ClientConfig::builder_with_provider(provider)
			.with_safe_default_protocol_versions()
			.map_err(|e| err!("TLS to the database: {e}"))?
			.dangerous()
			.with_custom_certificate_verifier(verifier);

		let config = match &tls.client {
			| None => builder.with_no_client_auth(),
			| Some(client) => {
				let (certs, key) = client_cert::load(client)?;
				builder
					.with_client_auth_cert(certs, key)
					.map_err(|e| err!("TLS to the database: sslcert/sslkey: {e}"))?
			},
		};

		Ok(Self(Arc::new(config)))
	}
}

fn verifier(
	roots: &Roots,
	provider: &Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
	let cannot = |e: &dyn std::fmt::Display| err!("TLS to the database: {e}");
	let verifier: Arc<dyn ServerCertVerifier> = match roots {
		| Roots::System => Arc::new(
			rustls_platform_verifier::Verifier::new(provider.clone()).map_err(|e| cannot(&e))?,
		),
		| Roots::File(path) => {
			let shown = path.display();
			let unreadable =
				|e: &dyn std::fmt::Display| cannot(&format!("sslrootcert {shown}: {e}"));
			let mut store = RootCertStore::empty();
			for cert in CertificateDer::pem_file_iter(path).map_err(|e| unreadable(&e))? {
				let cert = cert.map_err(|e| unreadable(&e))?;
				store.add(cert).map_err(|e| unreadable(&e))?;
			}

			WebPkiServerVerifier::builder_with_provider(Arc::new(store), provider.clone())
				.build()
				.map_err(|e| cannot(&e))?
		},
	};

	Ok(verifier)
}

impl MakeTlsConnect<tokio_postgres::Socket> for MakeRustls {
	type Error = io::Error;
	type Stream = Stream;
	type TlsConnect = Connect;

	/// tokio-postgres calls this for every host, whatever the sslmode, with an
	/// empty domain for a Unix socket: an unusable name fails only if TLS is
	/// actually negotiated.
	fn make_tls_connect(&mut self, domain: &str) -> io::Result<Connect> {
		Ok(Connect {
			connector: TlsConnector::from(self.0.clone()),
			name: ServerName::try_from(domain.to_owned()).ok(),
		})
	}
}

pub(super) struct Connect {
	connector: TlsConnector,
	name: Option<ServerName<'static>>,
}

impl TlsConnect<tokio_postgres::Socket> for Connect {
	type Error = io::Error;
	type Future = BoxFuture<'static, io::Result<Stream>>;
	type Stream = Stream;

	fn connect(self, socket: tokio_postgres::Socket) -> Self::Future {
		Box::pin(async move {
			let name = self.name.ok_or_else(|| {
				io::Error::new(io::ErrorKind::InvalidInput, "TLS needs a host name, not a socket")
			})?;

			self.connector
				.connect(name, socket)
				.await
				.map(Stream)
		})
	}
}

pub(super) struct Stream(client::TlsStream<tokio_postgres::Socket>);

impl TlsStream for Stream {
	fn channel_binding(&self) -> ChannelBinding {
		self.0
			.get_ref()
			.1
			.peer_certificates()
			.and_then(<[_]>::first)
			.and_then(|cert| binding::tls_server_end_point(cert))
			.map_or_else(ChannelBinding::none, ChannelBinding::tls_server_end_point)
	}
}

impl AsyncRead for Stream {
	fn poll_read(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &mut ReadBuf<'_>,
	) -> Poll<io::Result<()>> {
		Pin::new(&mut self.0).poll_read(cx, buf)
	}
}

impl AsyncWrite for Stream {
	fn poll_write(
		mut self: Pin<&mut Self>,
		cx: &mut Context<'_>,
		buf: &[u8],
	) -> Poll<io::Result<usize>> {
		Pin::new(&mut self.0).poll_write(cx, buf)
	}

	fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.0).poll_flush(cx)
	}

	fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
		Pin::new(&mut self.0).poll_shutdown(cx)
	}
}

/// libpq's verify-ca: a trusted chain, for whatever name.
#[derive(Debug)]
struct AnyName(Arc<dyn ServerCertVerifier>);

impl ServerCertVerifier for AnyName {
	fn verify_server_cert(
		&self,
		end_entity: &CertificateDer<'_>,
		intermediates: &[CertificateDer<'_>],
		server_name: &ServerName<'_>,
		ocsp: &[u8],
		now: UnixTime,
	) -> Result<ServerCertVerified, TlsError> {
		match self
			.0
			.verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
		{
			| Err(TlsError::InvalidCertificate(
				CertificateError::NotValidForName
				| CertificateError::NotValidForNameContext { .. },
			)) => Ok(ServerCertVerified::assertion()),
			| verified => verified,
		}
	}

	fn verify_tls12_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, TlsError> {
		self.0.verify_tls12_signature(message, cert, dss)
	}

	fn verify_tls13_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, TlsError> {
		self.0.verify_tls13_signature(message, cert, dss)
	}

	fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
		self.0.supported_verify_schemes()
	}
}

/// libpq's require without a root: encrypted, but to whichever server
/// answers. The handshake's signatures are still checked.
#[derive(Debug)]
struct NoIdentity(Arc<CryptoProvider>);

impl ServerCertVerifier for NoIdentity {
	fn verify_server_cert(
		&self,
		_: &CertificateDer<'_>,
		_: &[CertificateDer<'_>],
		_: &ServerName<'_>,
		_: &[u8],
		_: UnixTime,
	) -> Result<ServerCertVerified, TlsError> {
		Ok(ServerCertVerified::assertion())
	}

	fn verify_tls12_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, TlsError> {
		verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
	}

	fn verify_tls13_signature(
		&self,
		message: &[u8],
		cert: &CertificateDer<'_>,
		dss: &DigitallySignedStruct,
	) -> Result<HandshakeSignatureValid, TlsError> {
		verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
	}

	fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
		self.0
			.signature_verification_algorithms
			.supported_schemes()
	}
}
