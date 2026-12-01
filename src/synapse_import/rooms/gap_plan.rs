//! Which reserved mid-history gap each event Synapse backfilled into a room's
//! history goes into (`backfill::fill_gaps`), and whether the delta can fill
//! them at all (`shadow::backfill::classify`).

use ruma::RoomId;
use tuwunel_service::{Services, rooms::timeline::ImportGap};

pub(crate) struct Plan {
	pub(super) gaps: Vec<ImportGap>,

	/// Per event, the index of its gap; `None` for one that fits none.
	pub(super) into: Vec<Option<usize>>,

	/// Whether every required event has a gap; one without refuses the delta
	/// (`shadow::refusals`).
	pub(crate) fits_required: bool,
}

/// The gap each event at its depth (newest first) goes into.
pub(crate) async fn plan(services: &Services, room_id: &RoomId, events: &[(i64, bool)]) -> Plan {
	let gaps = services.timeline.import_gaps(room_id).await;
	let mut free: Vec<u64> = gaps.iter().map(ImportGap::free).collect();
	let (into, fits_required) = assign(&mut free, |gap, depth| gaps[gap].fits(depth), events);

	Plan { gaps, into, fits_required }
}

/// First fit, the required events before the others, so one that isn't
/// required never takes the last count a required one needs: `classify`
/// plans the required alone. A gap's events still go in newest first.
fn assign(
	free: &mut [u64],
	fits: impl Fn(usize, u64) -> bool,
	events: &[(i64, bool)],
) -> (Vec<Option<usize>>, bool) {
	let mut into = vec![None; events.len()];
	let mut fits_required = true;
	for pass_required in [true, false] {
		for (index, &(depth, required)) in events.iter().enumerate() {
			if required != pass_required {
				continue;
			}

			let gap = u64::try_from(depth)
				.ok()
				.and_then(|depth| (0..free.len()).find(|&gap| free[gap] > 0 && fits(gap, depth)));

			match gap {
				| Some(gap) => free[gap] = free[gap].saturating_sub(1),
				| None if required => fits_required = false,
				| None => {},
			}

			into[index] = gap;
		}
	}

	(into, fits_required)
}

#[cfg(test)]
mod tests {
	use super::assign;

	/// One gap between depths 40 and 50.
	fn between(_: usize, depth: u64) -> bool { (40..=50).contains(&depth) }

	#[test]
	fn a_required_event_takes_the_last_count_before_a_newer_optional_one() {
		let events = [(46, false), (45, true)];
		assert_eq!(assign(&mut [1], between, &events), (vec![None, Some(0)], true));
	}

	#[test]
	fn optional_events_take_what_the_required_leave() {
		let events = [(48, false), (46, true), (41, false), (30, false)];
		let into = vec![Some(0), Some(0), None, None];
		assert_eq!(assign(&mut [2], between, &events), (into, true));
	}

	#[test]
	fn a_required_event_outside_every_gap_refuses() {
		assert_eq!(assign(&mut [5], between, &[(30, true)]), (vec![None], false));
		assert_eq!(assign(&mut [0], between, &[(45, true)]), (vec![None], false), "no counts");
	}
}
