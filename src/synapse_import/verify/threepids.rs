//! Email addresses bound to active users, with the times Synapse validated
//! and added them; tuwunel binds no address Synapse didn't.

use std::collections::{BTreeMap, HashMap};

use futures::StreamExt;
use ruma::{MilliSecondsSinceUnixEpoch, OwnedUserId};
use tuwunel_core::Result;
use tuwunel_service::threepid::canonicalize_email;

use super::{
	super::{
		source::user_id,
		threepids::{synapse_threepids, timestamp},
	},
	Ctx, Verification,
};

const DOMAIN: &str = "threepids";

pub(super) type Times = (MilliSecondsSinceUnixEpoch, MilliSecondsSinceUnixEpoch);

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	let rows = synapse_threepids(ctx.services, ctx.source, ctx.mas).await?;
	let mut owners: HashMap<String, OwnedUserId> = HashMap::new();
	let mut expected: BTreeMap<OwnedUserId, BTreeMap<String, Times>> = BTreeMap::new();
	for row in rows {
		let Ok(user_id) = user_id(&row, 0) else {
			continue;
		};

		if !ctx.active.contains(&user_id) {
			continue;
		}

		let (medium, address): (&str, &str) = (row.get(1), row.get(2));
		let subject = format!("{user_id} {medium} {address}");
		if medium != "email" {
			ctx.out
				.excuse(DOMAIN, subject, "tuwunel binds email only");
			continue;
		}

		let Ok(email) = canonicalize_email(address) else {
			ctx.out
				.excuse(DOMAIN, subject, "not an address tuwunel accepts");
			continue;
		};

		if let Some(owner) = owners.get(&email)
			&& *owner != user_id
		{
			ctx.out
				.excuse(DOMAIN, subject, format!("already bound to {owner}"));
			continue;
		}

		owners.insert(email.clone(), user_id.clone());
		let times = (timestamp(row.get(3)), timestamp(row.get(4)));
		expected
			.entry(user_id)
			.or_default()
			.insert(email, times);
	}

	for user_id in ctx.active.clone() {
		let want = expected.remove(&user_id).unwrap_or_default();
		let have: BTreeMap<String, Times> = ctx
			.services
			.threepid
			.get_bindings(&user_id)
			.map(|binding| (binding.address, (binding.validated_at, binding.added_at)))
			.collect()
			.await;

		compare(&mut ctx.out, &user_id, &want, &have);
	}

	Ok(())
}

pub(super) fn compare(
	out: &mut Verification,
	user_id: &OwnedUserId,
	want: &BTreeMap<String, Times>,
	have: &BTreeMap<String, Times>,
) {
	for (email, times) in want {
		let subject = format!("{user_id} email {email}");
		match have.get(email) {
			| Some(have) if have == times => out.matched(DOMAIN),
			| Some(_) => out.differs(DOMAIN, subject, "validated_at or added_at"),
			| None => out.missing(DOMAIN, subject, "not bound"),
		}
	}

	for email in have
		.keys()
		.filter(|email| !want.contains_key(*email))
	{
		out.extra(DOMAIN, format!("{user_id} email {email}"), "not bound in Synapse");
	}
}
