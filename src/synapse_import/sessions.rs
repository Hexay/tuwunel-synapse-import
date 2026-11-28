//! Devices and their access and refresh tokens, so clients stay logged in.

mod last_seen;
mod open;

use std::collections::HashMap;

use ruma::{DeviceId, OwnedDeviceId, OwnedUserId, UserId, serde::Raw as RawJson};
use tuwunel_core::{Result, err};
use tuwunel_service::{Services, users::device::TOKEN_LENGTH};

use super::{
	Report,
	mas::{self, Mas},
	source::{Source, user_id},
};
use crate::source::Row;

pub(super) struct Token {
	pub(super) token: String,
	pub(super) valid_until_ms: Option<i64>,

	/// The refresh token the client holds alongside this access token.
	pub(super) refresh: Option<String>,

	/// From an OAuth 2.0 login, which tuwunel's OAuth endpoints serve.
	pub(super) oidc: bool,

	pub(super) predecessor: Option<Predecessor>,
}

/// The tokens a refresh replaced, which Synapse honours until the client uses
/// the new ones: its response may have been lost, so the client may still hold
/// these.
pub(super) struct Predecessor {
	/// Gone if Synapse deleted it.
	pub(super) token: Option<String>,
	pub(super) valid_until_ms: Option<i64>,
	pub(super) refresh: String,
}

/// Each device's current token.
pub(super) type Tokens = HashMap<(OwnedUserId, OwnedDeviceId), Token>;

pub(super) async fn import(
	services: &Services,
	source: &Source,
	mas: Option<&Mas>,
	report: &mut Report,
) -> Result {
	let mut tokens = match mas {
		| Some(mas) => mas::sessions::tokens(mas, services, report).await?,
		| None => latest_tokens(source, report).await?,
	};

	let rows = source.rows(last_seen::DEVICES, &[]).await?;

	for row in rows {
		let Some(user_id) = report.keep("devices", user_id(&row, 0)) else {
			continue;
		};

		if !services.users.is_active(&user_id).await {
			continue;
		}

		let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
		let token = tokens.remove(&(user_id.clone(), device_id.clone()));
		import_device(services, &row, &user_id, &device_id, token, report).await;
	}

	report_orphans(services, tokens, mas.is_some(), report).await;
	import_dehydrated(services, source, report).await
}

/// Opens the device's session (`open`), and marks an OAuth 2.0 session's
/// device.
async fn import_device(
	services: &Services,
	row: &Row,
	user_id: &UserId,
	device_id: &DeviceId,
	token: Option<Token>,
	report: &mut Report,
) {
	// Shorter access tokens are refused when issued; Synapse's `syt_` tokens are longer.
	let token = match token {
		| Some(token) if token.token.len() < TOKEN_LENGTH => {
			report.skip(format!(
				"{user_id} {device_id}: access token too short to keep; sign in again"
			));
			None
		},
		// Users::set_refresh_token asserts a refresh token isn't empty.
		| Some(token) if token.refresh.as_deref() == Some("") => {
			report.skip(format!(
				"{user_id} {device_id}: empty refresh token not kept; sign in again once the \
				 access token expires"
			));
			Some(Token { refresh: None, ..token })
		},
		| token => token,
	};

	if let Err(e) = open::open(services, row, user_id, device_id, token.as_ref()).await {
		report.skip(format!("{user_id} {device_id}: {e}"));
		return;
	}

	if let Err(e) = last_seen::import(services, row, user_id, device_id).await {
		report.skip(format!("{user_id} {device_id}: last seen: {e}"));
	}

	if token.as_ref().is_some_and(|token| token.oidc) {
		// An empty identity provider ID records it as unknown.
		services
			.users
			.mark_oidc_device(user_id, device_id, "");
	}

	Report::count(&mut report.devices);
	if token.is_some() {
		Report::count(&mut report.tokens);
	}
}

/// Tokens no imported device took: Synapse (or MAS) has a session whose device
/// row is missing, hidden, or was skipped.
async fn report_orphans(services: &Services, tokens: Tokens, mas: bool, report: &mut Report) {
	let mut orphans: Vec<_> = tokens.into_keys().collect();
	orphans.sort();

	let holder = if mas {
		"MAS has this session"
	} else {
		"Synapse has an access token"
	};
	for (user_id, device_id) in orphans {
		if services.users.is_active(&user_id).await {
			report.skip(format!(
				"{user_id} {device_id}: {holder}, but no such device was imported; sign in again"
			));
		}
	}
}

/// Synapse keeps a dehydrated device as a normal device, imported above, plus
/// its encrypted data.
async fn import_dehydrated(services: &Services, source: &Source, report: &mut Report) -> Result {
	let rows = source
		.rows(
			"SELECT user_id, device_id, device_data FROM dehydrated_devices ORDER BY user_id",
			&[],
		)
		.await?;

	for row in rows {
		let Some(user_id) = report.keep("dehydrated_devices", user_id(&row, 0)) else {
			continue;
		};

		if !services.users.is_active(&user_id).await {
			continue;
		}

		let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
		let device_data =
			RawJson::from_json_string(row.get(2)).map_err(|e| err!("invalid device data: {e}"));
		let Some(device_data) =
			report.keep(format_args!("{user_id} dehydrated device {device_id}"), device_data)
		else {
			continue;
		};

		// Its device row may have been skipped, which is reported already.
		if let Err(e) = services
			.users
			.set_dehydrated_device_data(&user_id, &device_id, device_data)
			.await
		{
			report.skip(format!("{user_id} dehydrated device {device_id}: {e}"));
			continue;
		}

		Report::count(&mut report.dehydrated_devices);
	}

	Ok(())
}

/// The newest access token of each device. Tokens a server admin uses to act as
/// someone else (`puppets_user_id`) are not sessions of that user. While that
/// token is unused, the tokens its refresh replaced come too ([`Predecessor`]).
pub(super) async fn latest_tokens(source: &Source, report: &mut Report) -> Result<Tokens> {
	let rows = source
		.rows(
			"SELECT a.user_id, a.device_id, a.token, a.valid_until_ms, r.token, p.token, \
			 pa.token, pa.valid_until_ms FROM (SELECT user_id, device_id, token, \
			 valid_until_ms, refresh_token_id, used, row_number() OVER (PARTITION BY user_id, \
			 device_id ORDER BY id DESC) AS n FROM access_tokens WHERE device_id IS NOT NULL \
			 AND puppets_user_id IS NULL) a LEFT JOIN refresh_tokens r ON r.id = \
			 a.refresh_token_id LEFT JOIN refresh_tokens p ON p.next_token_id = r.id AND \
			 (a.used IS NULL OR NOT a.used) LEFT JOIN access_tokens pa ON pa.refresh_token_id = \
			 p.id WHERE a.n = 1 ORDER BY a.user_id, a.device_id",
			&[],
		)
		.await?;

	let mut tokens = Tokens::with_capacity(rows.len());
	for row in rows {
		let Some(user_id) = report.keep("access_tokens", user_id(&row, 0)) else {
			continue;
		};

		let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
		let predecessor = row
			.get::<_, Option<String>>(5)
			.map(|refresh| Predecessor {
				token: row.get(6),
				valid_until_ms: row.get(7),
				refresh,
			});

		tokens.insert((user_id, device_id), Token {
			token: row.get(2),
			valid_until_ms: row.get(3),
			refresh: row.get(4),
			oidc: false,
			predecessor,
		});
	}

	Ok(tokens)
}
