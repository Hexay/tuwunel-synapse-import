//! To-device messages still queued for imported devices: each device's
//! queue holds Synapse's messages, in Synapse's order, and nothing else.

use std::{collections::BTreeMap, future::ready, pin::pin};

use futures::{StreamExt, TryStreamExt};
use ruma::{OwnedDeviceId, OwnedUserId};
use tuwunel_core::Result;

use super::{
	super::{
		inbox::{INBOX_SQL, Message},
		source::user_id,
	},
	Ctx, Verification,
};

const DOMAIN: &str = "to_device";

type Device = (OwnedUserId, OwnedDeviceId);

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	let mut expected: BTreeMap<Device, Vec<Message>> = BTreeMap::new();
	let mut rows = pin!(ctx.source.stream(INBOX_SQL, &[]).await?);
	while let Some(row) = rows.try_next().await? {
		let Ok(user_id) = user_id(&row, 0) else {
			continue;
		};

		let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
		if !ctx.has_device(&user_id, &device_id) {
			continue;
		}

		match serde_json::from_str::<Message>(row.get(2)) {
			| Ok(message) => expected
				.entry((user_id, device_id))
				.or_default()
				.push(message),
			| Err(e) => ctx
				.out
				.excuse(DOMAIN, format!("{user_id} {device_id}"), e),
		}
	}

	let devices: Vec<Device> = ctx
		.devices
		.iter()
		.flat_map(|(user_id, devices)| {
			devices
				.iter()
				.map(move |device_id| (user_id.clone(), device_id.clone()))
		})
		.collect();

	for device in devices {
		let have: Vec<Message> = ctx
			.services
			.users
			.get_to_device_events(&device.0, &device.1, None, None)
			.filter_map(|(_, event)| ready(serde_json::from_str(event.json().get()).ok()))
			.collect()
			.await;

		let want = expected.remove(&device).unwrap_or_default();
		compare(&mut ctx.out, &device, &want, &have);
	}

	Ok(())
}

/// One device's queue: each message matched in order, or the first place the
/// two queues part.
pub(super) fn compare(
	out: &mut Verification,
	device: &Device,
	want: &[Message],
	have: &[Message],
) {
	let subject = format!("{} {}", device.0, device.1);
	let common = want.len().min(have.len());
	if let Some(at) = (0..common).find(|&i| want[i] != have[i]) {
		out.differs(DOMAIN, subject, format!("message {at} differs (of {})", want.len()));
		return;
	}

	for _ in 0..common {
		out.matched(DOMAIN);
	}

	if let Some(missing) = want.len().checked_sub(common).filter(|&n| n > 0) {
		out.missing(DOMAIN, &subject, format!("{missing} of {} messages", want.len()));
	}

	if let Some(extra) = have.len().checked_sub(common).filter(|&n| n > 0) {
		out.extra(DOMAIN, subject, format!("{extra} messages Synapse doesn't queue"));
	}
}
