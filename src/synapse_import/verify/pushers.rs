//! Pushers of active users: each Synapse pusher the import could store is
//! stored the same and tied to its device; tuwunel has none of its own.

use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use ruma::{OwnedUserId, api::client::push::Pusher};
use tuwunel_core::Result;

use super::{
	super::pushers::{SynapsePusher, synapse_pushers},
	Ctx,
};

const DOMAIN: &str = "pushers";

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	let mut expected: BTreeMap<OwnedUserId, BTreeSet<String>> = BTreeMap::new();
	for pusher in synapse_pushers(ctx.source).await? {
		let Ok(user_id) = &pusher.user_id else {
			ctx.out
				.excuse(DOMAIN, &pusher.pushkey, "Synapse stored an invalid user ID");
			continue;
		};

		if !ctx.active.contains(user_id) {
			continue;
		}

		let subject = format!("{user_id} {}", pusher.pushkey);
		if let Some(why) = expect(ctx, user_id, &pusher).await {
			ctx.out.excuse(DOMAIN, subject, why);
			continue;
		}

		expected
			.entry(user_id.clone())
			.or_default()
			.insert(pusher.pushkey.clone());
		compare(ctx, user_id, &pusher, &subject).await;
	}

	for user_id in ctx.active.clone() {
		let want = expected.get(&user_id);
		let pushkeys: Vec<String> = ctx
			.services
			.pusher
			.get_pushkeys(&user_id)
			.map(ToOwned::to_owned)
			.collect()
			.await;

		for pushkey in pushkeys {
			if want.is_none_or(|want| !want.contains(&pushkey)) {
				ctx.out.extra(
					DOMAIN,
					format!("{user_id} {pushkey}"),
					"not a pusher Synapse imports",
				);
			}
		}
	}

	Ok(())
}

/// Why the import leaves this pusher out, as its report says; `None` when it
/// stores it.
async fn expect(ctx: &Ctx<'_>, user_id: &OwnedUserId, pusher: &SynapsePusher) -> Option<String> {
	let Some(device_id) = &pusher.device_id else {
		return Some("no session to attach it to".to_owned());
	};

	if !ctx.has_device(user_id, device_id) {
		return Some(format!("its device {device_id} isn't imported"));
	}

	if !pusher.enabled {
		return Some("disabled".to_owned());
	}

	let post = match &pusher.post {
		| Ok(post) => post,
		| Err(e) => return Some(e.to_string()),
	};

	ctx.services
		.pusher
		.check_pusher(user_id, &post.pusher)
		.await
		.err()
		.map(|e| format!("tuwunel refuses it: {e}"))
}

async fn compare(
	ctx: &mut Ctx<'_>,
	user_id: &OwnedUserId,
	pusher: &SynapsePusher,
	subject: &str,
) {
	let pusher_service = &ctx.services.pusher;
	let Ok(have) = pusher_service
		.get_pusher(user_id, &pusher.pushkey)
		.await
	else {
		ctx.out.missing(DOMAIN, subject, "no such pusher");
		return;
	};

	let device = pusher_service
		.get_pusher_device(&pusher.pushkey)
		.await
		.ok();
	if device != pusher.device_id {
		ctx.out
			.differs(DOMAIN, subject, format!("device: tuwunel {device:?}"));
		return;
	}

	let want = pusher.post.as_ref().map(|post| &post.pusher).ok();
	match differing(want, &have) {
		| None => ctx.out.matched(DOMAIN),
		| Some(fields) => ctx.out.differs(DOMAIN, subject, fields),
	}
}

/// The fields in which tuwunel's pusher differs from Synapse's, if any.
pub(super) fn differing(want: Option<&Pusher>, have: &Pusher) -> Option<String> {
	let as_json = |pusher: &Pusher| serde_json::to_value(pusher).unwrap_or_default();
	let have = as_json(have);
	let want = want.map(as_json).unwrap_or_default();
	let (Some(want), Some(have)) = (want.as_object(), have.as_object()) else {
		return Some("unreadable".to_owned());
	};

	let fields: BTreeSet<&str> = want
		.keys()
		.chain(have.keys())
		.filter(|field| want.get(*field) != have.get(*field))
		.map(String::as_str)
		.collect();

	(!fields.is_empty()).then(|| fields.into_iter().collect::<Vec<_>>().join(", "))
}
