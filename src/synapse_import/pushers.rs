//! Pushers: where each session's notifications go (a phone's push gateway, or
//! email).

use ruma::{
	OwnedDeviceId, OwnedUserId,
	api::client::push::set_pusher::v3::{PusherAction, PusherPostData},
};
use serde_json::{Value, json};
use tuwunel_core::Result;
use tuwunel_service::Services;

use super::{
	Report, failpoint,
	source::{Source, json, user_id},
};
use crate::source::Row;

/// One Synapse pusher row, read the same way by the import and its verify.
pub(super) struct SynapsePusher {
	pub(super) user_id: Result<OwnedUserId>,
	/// Older pushers name their session through the access token, not a device.
	pub(super) device_id: Option<OwnedDeviceId>,
	pub(super) pushkey: String,
	pub(super) enabled: bool,
	pub(super) email: bool,
	/// A NULL lang fails to parse, so the pusher is reported.
	pub(super) post: Result<PusherPostData>,
}

pub(super) async fn synapse_pushers(source: &Source) -> Result<Vec<SynapsePusher>> {
	let rows = source
		.rows(
			"SELECT p.user_name, coalesce(p.device_id, t.device_id), p.pushkey, \
			 coalesce(p.enabled, true), p.kind, p.app_id, p.app_display_name, \
			 p.device_display_name, p.lang, p.profile_tag, p.data FROM pushers p LEFT JOIN \
			 access_tokens t ON t.id = p.access_token ORDER BY p.user_name, p.id",
			&[],
		)
		.await?;

	Ok(rows.iter().map(parse).collect())
}

fn parse(row: &Row) -> SynapsePusher {
	let pushkey: &str = row.get(2);
	let data = row
		.get::<_, Option<&str>>(10)
		.map(json)
		.transpose()
		.map(|data| data.unwrap_or_else(|| Value::Object(Default::default())));

	let post = data.and_then(|data| {
		Ok(serde_json::from_value::<PusherPostData>(json!({
			"pushkey": pushkey,
			"kind": row.get::<_, &str>(4),
			"app_id": row.get::<_, &str>(5),
			"app_display_name": row.get::<_, &str>(6),
			"device_display_name": row.get::<_, &str>(7),
			"lang": row.get::<_, Option<&str>>(8),
			"profile_tag": row.get::<_, Option<&str>>(9),
			"data": data,
		}))?)
	});

	SynapsePusher {
		user_id: user_id(row, 0),
		device_id: row
			.get::<_, Option<String>>(1)
			.map(OwnedDeviceId::from),
		pushkey: pushkey.to_owned(),
		enabled: row.get(3),
		email: row.get::<_, &str>(4) == "email",
		post,
	}
}

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	for pusher in synapse_pushers(source).await? {
		let SynapsePusher {
			user_id,
			device_id,
			pushkey,
			enabled,
			email,
			post,
		} = pusher;
		let Some(user_id) = report.keep("pusher", user_id) else {
			continue;
		};

		if !services.users.is_active(&user_id).await {
			continue;
		}

		let Some(device_id) = device_id else {
			report.skip(format!("{user_id} pusher {pushkey}: no session to attach it to"));
			continue;
		};

		if !services
			.users
			.device_exists(&user_id, &device_id)
			.await
		{
			report.skip(format!(
				"{user_id} pusher {pushkey}: its session {device_id} wasn't imported; the app \
				 registers it again on its next sign-in"
			));
			continue;
		}

		if !enabled {
			report.skip(format!("{user_id} pusher {pushkey}: disabled pushers aren't imported"));
			continue;
		}

		let result = match post {
			| Ok(post) =>
				services
					.pusher
					.set_pusher(&user_id, &device_id, &PusherAction::Post(post))
					.await,
			| Err(e) => Err(e),
		};

		match result {
			| Ok(()) => {
				Report::count(&mut report.pushers);
				failpoint::reached("pushers", report.pushers).await;
			},
			| Err(e) if email => report.skip(format!(
				"{user_id} email pusher {pushkey}: {e} Email pushers need [global.smtp] set and \
				 the address on the account before the import."
			)),
			| Err(e) => report.skip(format!("{user_id} pusher {pushkey}: {e}")),
		}
	}

	Ok(())
}
