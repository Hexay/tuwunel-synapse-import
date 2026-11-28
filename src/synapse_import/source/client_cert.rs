//! libpq's `sslcert`/`sslkey`: the client certificate chain and its key.

use std::{os::unix::fs::MetadataExt, path::Path};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tuwunel_core::{Err, Result, err};

use super::conninfo::ClientCert;

pub(super) fn load(
	client: &ClientCert,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)> {
	let unreadable = |path: &Path, e: &dyn std::fmt::Display| {
		err!("TLS to the database: {}: {e}", path.display())
	};

	let certs = CertificateDer::pem_file_iter(&client.cert)
		.map_err(|e| unreadable(&client.cert, &e))?
		.collect::<Result<Vec<_>, _>>()
		.map_err(|e| unreadable(&client.cert, &e))?;

	key_mode_ok(&client.key)?;
	let key =
		PrivateKeyDer::from_pem_file(&client.key).map_err(|e| unreadable(&client.key, &e))?;

	Ok((certs, key))
}

/// libpq's rule: a key others can read is refused, unless root owns it and
/// only its group may read it.
fn key_mode_ok(path: &Path) -> Result {
	let meta = std::fs::metadata(path)
		.map_err(|e| err!("TLS to the database: sslkey {}: {e}", path.display()))?;

	let mode = meta.mode() & 0o777;
	let allowed = if meta.uid() == 0 { 0o640 } else { 0o600 };
	if mode & !allowed != 0 {
		return Err!(
			"TLS to the database: sslkey {} has group or world access (mode {mode:o}); it must \
			 be 0600, or 0640 owned by root",
			path.display()
		);
	}

	Ok(())
}
