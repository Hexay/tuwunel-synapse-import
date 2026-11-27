//! Signatures uploaded through /keys/signatures/upload. Synapse keeps them
//! apart from the keys they sign; tuwunel stores them inside the signed key,
//! after checking them.

use tuwunel_core::Result;
use tuwunel_service::Services;

use super::super::{
	Report,
	source::{Source, user_id},
};

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	let rows = source
		.rows(
			"SELECT user_id, key_id, target_user_id, target_device_id, signature FROM \
			 e2e_cross_signing_signatures ORDER BY user_id, target_user_id, target_device_id",
			&[],
		)
		.await?;

	for row in rows {
		let users = user_id(&row, 0).and_then(|signer| Ok((signer, user_id(&row, 2)?)));
		let Some((signer, target)) = report.keep("cross-signing signature", users) else {
			continue;
		};

		if !services.users.is_active(&signer).await {
			continue;
		}

		let target_key: String = row.get(3);
		let signature = [(row.get::<_, String>(1), row.get::<_, String>(4))];

		match services
			.users
			.sign_key(&target, &target_key, signature.into(), &signer)
			.await
		{
			| Ok(()) => Report::count(&mut report.signatures),
			| Err(e) =>
				report.skip(format!("{signer}'s signature on {target} {target_key}: {e}")),
		}
	}

	Ok(())
}
