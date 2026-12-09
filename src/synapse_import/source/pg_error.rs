//! PostgreSQL errors with the server's reason: `tokio_postgres::Error`'s own
//! Display stops at its kind, so a refused connection read only `db error`.

use std::{error::Error as _, fmt};

/// Displays as the server's severity, SQLSTATE, message, detail and hint;
/// for an error the server didn't send, as the error and each of its sources.
/// Neither names the connection string or its password.
pub(super) struct Reason<'a>(pub(super) &'a tokio_postgres::Error);

impl fmt::Display for Reason<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		if let Some(db) = self.0.as_db_error() {
			write!(f, "{} {}: {}", db.severity(), db.code().code(), db.message())?;
			if let Some(detail) = db.detail() {
				write!(f, " (DETAIL: {detail})")?;
			}
			if let Some(hint) = db.hint() {
				write!(f, " (HINT: {hint})")?;
			}
			return Ok(());
		}

		write!(f, "{}", self.0)?;
		let mut source = self.0.source();
		while let Some(cause) = source {
			write!(f, ": {cause}")?;
			source = cause.source();
		}

		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use tokio::{
		io::{AsyncReadExt, AsyncWriteExt},
		net::TcpListener,
	};
	use tokio_postgres::{Config, NoTls, config::SslMode};

	use super::Reason;

	/// Connects to a server that answers the startup message with an
	/// ErrorResponse of these fields, as PostgreSQL refuses a login.
	async fn refused_with(fields: &[(u8, &str)]) -> String {
		let listener = TcpListener::bind("127.0.0.1:0")
			.await
			.expect("a port");
		let port = listener.local_addr().expect("bound").port();
		let mut body = Vec::new();
		for (field, value) in fields {
			body.push(*field);
			body.extend_from_slice(value.as_bytes());
			body.push(0);
		}
		body.push(0);

		let server = tokio::spawn(async move {
			let (mut socket, _) = listener.accept().await.expect("the client");
			let len = socket.read_u32().await.expect("startup length");
			let mut startup = vec![0; usize::try_from(len.saturating_sub(4)).expect("fits")];
			socket
				.read_exact(&mut startup)
				.await
				.expect("startup message");
			socket.write_u8(b'E').await.expect("sent");
			socket
				.write_u32(
					u32::try_from(body.len())
						.expect("small")
						.saturating_add(4),
				)
				.await
				.expect("sent");
			socket.write_all(&body).await.expect("sent");
		});

		let error = Config::new()
			.host("127.0.0.1")
			.port(port)
			.user("synapse")
			.password("hunter2")
			.dbname("synapse")
			.ssl_mode(SslMode::Disable)
			.connect(NoTls)
			.await
			.err()
			.expect("the server refuses");
		server.await.expect("the server ran");

		Reason(&error).to_string()
	}

	#[tokio::test]
	async fn names_the_servers_refusal() {
		let reason = refused_with(&[
			(b'S', "FATAL"),
			(b'V', "FATAL"),
			(b'C', "53300"),
			(b'M', "sorry, too many clients already"),
		])
		.await;

		assert_eq!(reason, "FATAL 53300: sorry, too many clients already");
	}

	#[tokio::test]
	async fn keeps_detail_and_hint_but_not_the_password() {
		let reason = refused_with(&[
			(b'S', "FATAL"),
			(b'C', "28P01"),
			(b'M', "password authentication failed for user \"synapse\""),
			(b'D', "Role \"synapse\" does not exist."),
			(b'H', "Check pg_hba.conf."),
		])
		.await;

		assert_eq!(
			reason,
			"FATAL 28P01: password authentication failed for user \"synapse\" (DETAIL: Role \
			 \"synapse\" does not exist.) (HINT: Check pg_hba.conf.)"
		);
		assert!(!reason.contains("hunter2"), "{reason}");
	}

	#[test]
	fn names_the_cause_of_a_client_side_error() {
		let error = "host=x port=notaport"
			.parse::<Config>()
			.expect_err("an invalid port");

		assert_eq!(
			Reason(&error).to_string(),
			"invalid connection string: invalid value for option `port`"
		);
	}
}
