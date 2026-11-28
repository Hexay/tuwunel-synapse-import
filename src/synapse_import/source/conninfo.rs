//! A libpq connection string or URL, split into what tokio-postgres reads and
//! the TLS settings it doesn't: libpq's `sslmode` values `verify-ca` and
//! `verify-full`, and `sslrootcert`.

use std::path::PathBuf;

use tokio_postgres::{
	Config,
	config::{Host, SslMode},
};
use tuwunel_core::{Err, Result, err};
use url::Url;

/// How the server's certificate is checked, as libpq's `sslmode` says.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verify {
	/// disable, allow, prefer, and require without `sslrootcert`: libpq checks
	/// no certificate in these modes.
	Nothing,
	/// verify-ca, or require with `sslrootcert`: signed by a trusted root.
	Chain(Roots),
	/// verify-full: also issued for the host connected to.
	Full(Roots),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Roots {
	/// The platform's store: no `sslrootcert`, or `sslrootcert=system`.
	System,
	File(PathBuf),
}

pub(super) fn parse(conninfo: &str) -> Result<(Config, Verify)> {
	let is_url = conninfo.starts_with("postgres://") || conninfo.starts_with("postgresql://");
	let mut pairs = match is_url {
		| true => url_pairs(conninfo)?,
		| false => keyword_pairs(conninfo)?,
	};

	let take = |pairs: &mut Vec<(String, String)>, key: &str| {
		let at = pairs.iter().rposition(|(k, _)| k == key)?;
		let value = pairs.remove(at).1;
		pairs.retain(|(k, _)| k != key);
		Some(value)
	};

	for key in ["sslcert", "sslkey", "sslpassword", "sslcrl", "sslcrldir"] {
		if take(&mut pairs, key).is_some() {
			return Err!("the connection string:{key} is not supported (no client certificates)");
		}
	}

	let roots = take(&mut pairs, "sslrootcert").map(|root| match root.as_str() {
		| "system" => Roots::System,
		| _ => Roots::File(root.into()),
	});

	let mode = take(&mut pairs, "sslmode").unwrap_or_else(|| "prefer".to_owned());
	let (tokio_mode, verify) = match (mode.as_str(), roots) {
		| ("disable", _) => ("disable", Verify::Nothing),
		| ("allow" | "prefer", _) => ("prefer", Verify::Nothing),
		| ("require", None) => ("require", Verify::Nothing),
		| ("require" | "verify-ca", roots) =>
			("require", Verify::Chain(roots.unwrap_or(Roots::System))),
		| ("verify-full", roots) => ("require", Verify::Full(roots.unwrap_or(Roots::System))),
		| (other, _) =>
			return Err!("the connection string:sslmode {other:?} is not a libpq sslmode"),
	};

	pairs.push(("sslmode".to_owned(), tokio_mode.to_owned()));
	let config = match is_url {
		| true => rebuild_url(conninfo, &pairs)?,
		| false => rebuild_keywords(&pairs),
	};

	let mut config = config
		.parse::<Config>()
		.map_err(|e| err!("the connection string:cannot read the connection string: {e}"))?;

	if unix_sockets_only(&config) {
		config.ssl_mode(SslMode::Disable);
		return Ok((config, Verify::Nothing));
	}

	Ok((config, verify))
}

/// libpq ignores `sslmode` on Unix sockets; tokio-postgres would still offer
/// TLS there, and rustls can't name a socket path, so every such connection
/// failed with a handshake error (matrix-docker-ansible-deploy's default).
fn unix_sockets_only(config: &Config) -> bool {
	let hosts = config.get_hosts();
	!hosts.is_empty()
		&& hosts
			.iter()
			.all(|host| matches!(host, Host::Unix(_)))
}

fn url_pairs(conninfo: &str) -> Result<Vec<(String, String)>> {
	let url = Url::parse(conninfo).map_err(|e| err!("the database URL:{e}"))?;

	Ok(url
		.query_pairs()
		.map(|(k, v)| (k.into_owned(), v.into_owned()))
		.collect())
}

fn rebuild_url(conninfo: &str, pairs: &[(String, String)]) -> Result<String> {
	let mut url = Url::parse(conninfo).map_err(|e| err!("the database URL:{e}"))?;
	url.query_pairs_mut().clear().extend_pairs(pairs);
	Ok(url.into())
}

/// `key = value` pairs, values optionally single-quoted, `\` escaping.
fn keyword_pairs(conninfo: &str) -> Result<Vec<(String, String)>> {
	let mut pairs = Vec::new();
	let mut chars = conninfo.chars().peekable();
	let skip_space = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
		while chars.next_if(|c| c.is_whitespace()).is_some() {}
	};

	loop {
		skip_space(&mut chars);
		let mut key = String::new();
		while let Some(c) = chars.next_if(|c| *c != '=' && !c.is_whitespace()) {
			key.push(c);
		}

		if key.is_empty() {
			return Ok(pairs);
		}

		skip_space(&mut chars);
		if chars.next() != Some('=') {
			return Err!("the connection string:{key:?} in the connection string has no value");
		}

		skip_space(&mut chars);
		let quoted = chars.next_if_eq(&'\'').is_some();
		let mut value = String::new();
		loop {
			match chars.next() {
				| Some('\\') => value.extend(chars.next()),
				| Some('\'') if quoted => break,
				| Some(c) if quoted || !c.is_whitespace() => value.push(c),
				| None if quoted =>
					return Err!("the connection string:unterminated quote after {key}="),
				| _ => break,
			}
		}

		pairs.push((key, value));
	}
}

fn rebuild_keywords(pairs: &[(String, String)]) -> String {
	pairs
		.iter()
		.map(|(k, v)| format!("{k}='{}'", v.replace('\\', "\\\\").replace('\'', "\\'")))
		.collect::<Vec<_>>()
		.join(" ")
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use tokio_postgres::config::SslMode;

	use super::{Roots, Verify, parse};

	#[test]
	fn libpq_modes_map_to_verification() {
		let cases = [
			("host=db", SslMode::Prefer, Verify::Nothing),
			("host=db sslmode=disable", SslMode::Disable, Verify::Nothing),
			("host=db sslmode=require", SslMode::Require, Verify::Nothing),
			("host=db sslmode=verify-ca", SslMode::Require, Verify::Chain(Roots::System)),
			(
				"host=db sslmode=require sslrootcert=/ca.pem",
				SslMode::Require,
				Verify::Chain(Roots::File(PathBuf::from("/ca.pem"))),
			),
			(
				"host=db sslmode=verify-full sslrootcert=system",
				SslMode::Require,
				Verify::Full(Roots::System),
			),
		];

		for (conninfo, mode, verify) in cases {
			let (config, found) = parse(conninfo).expect(conninfo);
			assert_eq!(config.get_ssl_mode(), mode, "{conninfo}");
			assert_eq!(found, verify, "{conninfo}");
		}
	}

	#[test]
	fn urls_keep_everything_else() {
		let (config, verify) = parse(
			"postgresql://synapse:p%40ss@db.example:6432/synapse?sslmode=verify-full&\
			 sslrootcert=/ca.pem&application_name=import",
		)
		.expect("a URL");

		assert_eq!(config.get_user(), Some("synapse"));
		assert_eq!(config.get_password(), Some(b"p@ss".as_slice()));
		assert_eq!(config.get_dbname(), Some("synapse"));
		assert_eq!(config.get_ports(), [6432]);
		assert_eq!(config.get_application_name(), Some("import"));
		assert_eq!(verify, Verify::Full(Roots::File(PathBuf::from("/ca.pem"))));
	}

	#[test]
	fn quoted_keyword_values() {
		let (config, _) =
			parse("host = db password='it\\'s a secret' dbname=synapse").expect("parsed");
		assert_eq!(config.get_password(), Some(b"it's a secret".as_slice()));
		assert_eq!(config.get_dbname(), Some("synapse"));
	}

	#[test]
	fn unix_sockets_never_offer_tls() {
		for conninfo in [
			"host=/run-postgres dbname=synapse",
			"host=/run-postgres sslmode=verify-full",
			"postgresql://synapse@%2Frun-postgres/synapse",
		] {
			let (config, verify) = parse(conninfo).expect(conninfo);
			assert_eq!(config.get_ssl_mode(), SslMode::Disable, "{conninfo}");
			assert_eq!(verify, Verify::Nothing, "{conninfo}");
		}

		let (config, _) = parse("host=/run-postgres,db").expect("mixed hosts");
		assert_eq!(config.get_ssl_mode(), SslMode::Prefer);
	}

	#[test]
	fn unsupported_settings_are_refused() {
		for conninfo in [
			"host=db sslmode=verify-everything",
			"host=db sslcert=/c.pem",
			"host=db password='open",
		] {
			parse(conninfo).unwrap_err();
		}
	}
}
