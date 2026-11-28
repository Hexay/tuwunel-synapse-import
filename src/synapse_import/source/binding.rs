//! SCRAM's `tls-server-end-point` channel binding (RFC 5929): the server
//! certificate's hash, with the hash of the certificate's own signature
//! algorithm (SHA-256 for MD5 and SHA-1). As in libpq, a certificate signed
//! some other way (RSA-PSS, Ed25519) has no binding, so `channel_binding=
//! require` refuses it.

use sha2::{Digest, Sha256, Sha384, Sha512};

const RSA: &[u8] = &[0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01];
const ECDSA: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04];

/// The binding data for a DER certificate, if its algorithm has one.
pub(super) fn tls_server_end_point(cert: &[u8]) -> Option<Vec<u8>> {
	let hash = match signature_oid(cert)? {
		// md5, sha1, sha256 WithRSAEncryption
		| [rsa @ .., 4 | 5 | 11] if rsa == RSA => Hash::Sha256,
		| [rsa @ .., 12] if rsa == RSA => Hash::Sha384,
		| [rsa @ .., 13] if rsa == RSA => Hash::Sha512,
		// ecdsa-with-SHA1, ecdsa-with-SHA256/384/512
		| [ecdsa @ .., 1] if ecdsa == ECDSA => Hash::Sha256,
		| [ecdsa @ .., 3, 2] if ecdsa == ECDSA => Hash::Sha256,
		| [ecdsa @ .., 3, 3] if ecdsa == ECDSA => Hash::Sha384,
		| [ecdsa @ .., 3, 4] if ecdsa == ECDSA => Hash::Sha512,
		| _ => return None,
	};

	Some(match hash {
		| Hash::Sha256 => Sha256::digest(cert).to_vec(),
		| Hash::Sha384 => Sha384::digest(cert).to_vec(),
		| Hash::Sha512 => Sha512::digest(cert).to_vec(),
	})
}

enum Hash {
	Sha256,
	Sha384,
	Sha512,
}

/// `Certificate.signatureAlgorithm.algorithm`'s encoded OID: the second
/// element of the outer SEQUENCE, after `tbsCertificate`.
fn signature_oid(cert: &[u8]) -> Option<&[u8]> {
	let (0x30, outer, _) = element(cert)? else {
		return None;
	};

	let (0x30, _tbs, rest) = element(outer)? else {
		return None;
	};

	let (0x30, algorithm, _) = element(rest)? else {
		return None;
	};

	match element(algorithm)? {
		| (0x06, oid, _) => Some(oid),
		| _ => None,
	}
}

/// One DER element: its tag, its contents, and what follows it.
fn element(der: &[u8]) -> Option<(u8, &[u8], &[u8])> {
	let (&tag, rest) = der.split_first()?;
	let (&first, rest) = rest.split_first()?;
	let (len, rest) = match first {
		| short @ 0..=0x7F => (usize::from(short), rest),
		| long @ 0x81..=0x84 => {
			let count = usize::from(long & 0x7F);
			let bytes = rest.get(..count)?;
			let len = bytes
				.iter()
				.fold(0_usize, |len, &b| (len << 8) | usize::from(b));

			(len, rest.get(count..)?)
		},
		| _ => return None,
	};

	Some((tag, rest.get(..len)?, rest.get(len..)?))
}

#[cfg(test)]
mod tests {
	use super::{element, signature_oid, tls_server_end_point};

	fn cert(oid: &[u8]) -> Vec<u8> {
		let tbs = [0x30, 0x03, 0x02, 0x01, 0x01];
		let oid_len = u8::try_from(oid.len()).expect("short");
		let mut algorithm = vec![0x30, oid_len.checked_add(2).expect("short"), 0x06, oid_len];
		algorithm.extend_from_slice(oid);
		let body: Vec<u8> = [&tbs[..], &algorithm, &[0x03, 0x01, 0x00]].concat();
		let mut der = vec![0x30, 0x81, u8::try_from(body.len()).expect("short")];
		der.extend(body);
		der
	}

	#[test]
	fn hash_follows_the_signature_algorithm() {
		let sha256_rsa = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 11];
		let sha1_rsa = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 5];
		let sha384_ecdsa = [0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 3, 3];
		let pss = [0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x01, 10];
		let ed25519 = [0x2B, 0x65, 0x70];

		assert_eq!(signature_oid(&cert(&sha256_rsa)), Some(&sha256_rsa[..]));
		let len = |oid: &[u8]| tls_server_end_point(&cert(oid)).map(|hash| hash.len());
		assert_eq!(len(&sha256_rsa), Some(32));
		assert_eq!(len(&sha1_rsa), Some(32));
		assert_eq!(len(&sha384_ecdsa), Some(48));
		assert_eq!(len(&pss), None);
		assert_eq!(len(&ed25519), None);
	}

	#[test]
	fn truncated_der_is_no_binding() {
		assert_eq!(element(&[0x30, 0x82, 0x01]), None);
		assert_eq!(tls_server_end_point(&[0x30, 0x05, 0x30]), None);
		assert_eq!(tls_server_end_point(&[]), None);
	}
}
