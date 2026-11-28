//! The order the spec gives a space's children: by a valid `order` (children
//! without one last), then by their m.space.child event's origin_server_ts,
//! then by room ID. Synapse sorts the same way.

use tuwunel_matrix::Event;

pub(super) fn sort_children<E: Event>(children: &mut [E]) { children.sort_by_cached_key(key); }

fn key<E: Event>(child: &E) -> (bool, Option<String>, u64, String) {
	let order = child
		.get_content_as_value()
		.get("order")
		.and_then(|order| order.as_str())
		.filter(|order| valid(order))
		.map(ToOwned::to_owned);

	(
		order.is_none(),
		order,
		child.origin_server_ts().get().into(),
		child.state_key().unwrap_or_default().to_owned(),
	)
}

fn valid(order: &str) -> bool {
	order.len() <= 50
		&& order
			.bytes()
			.all(|byte| (0x20..=0x7E).contains(&byte))
}

#[cfg(test)]
mod tests {
	#[test]
	fn order_strings_are_printable_ascii_up_to_50() {
		assert!(super::valid("a~ "));
		assert!(!super::valid("\u{e9}"));
		assert!(!super::valid(&"a".repeat(51)));
	}
}
