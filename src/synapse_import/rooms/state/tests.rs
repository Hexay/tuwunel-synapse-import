//! Keys: 1 is m.room.create, 2 and 3 are members. Events are numbered after
//! their key: 10 the create event, 20 and 21 two memberships of key 2.

use std::collections::HashMap;

use tuwunel_service::rooms::state_compressor::CompressedState;

use super::{Before, Group, State, StateGroups, compress};

type Delta = Vec<(u64, u64)>;

fn state_groups<const N: usize>(groups: [(i64, Option<i64>, Delta); N]) -> StateGroups {
	StateGroups {
		groups: groups
			.into_iter()
			.map(|(id, parent, delta)| (id, Group { parent, delta, removed: Vec::new() }))
			.collect(),
		cache: HashMap::new(),
		dropped: 0,
	}
}

fn state(entries: &[(u64, u64)]) -> State { entries.iter().copied().collect() }

#[test]
fn state_applies_deltas_from_the_root() {
	let mut groups = state_groups([
		(1, None, vec![(1, 10)]),
		(2, Some(1), vec![(2, 20)]),
		(3, Some(2), vec![(2, 21)]),
	]);

	let built = groups.state(3).expect("every group is present");
	assert_eq!(built, &state(&[(1, 10), (2, 21)]));
}

#[test]
fn a_removed_key_leaves_the_state_from_its_group_on() {
	let mut groups = state_groups([
		(1, None, vec![(1, 10), (2, 20), (3, 30)]),
		(2, Some(1), vec![(2, 21)]),
		(3, Some(2), vec![(3, 31)]),
	]);
	groups
		.groups
		.get_mut(&2)
		.expect("group 2")
		.removed = vec![3];

	assert_eq!(groups.state(2).expect("present"), &state(&[(1, 10), (2, 21)]));
	assert_eq!(groups.state(3).expect("present"), &state(&[(1, 10), (2, 21), (3, 31)]));
	assert_eq!(groups.parent_before(2, 2, 21), None, "the delta drops a key too");
}

#[test]
fn state_of_a_missing_ancestor_is_an_error() {
	let mut groups = state_groups([(2, Some(1), vec![(2, 20)])]);

	groups.state(2).unwrap_err();
}

#[test]
fn a_parent_cycle_is_an_error() {
	let mut groups = state_groups([
		(1, Some(3), vec![(1, 10)]),
		(2, Some(1), vec![(2, 20)]),
		(3, Some(2), vec![(2, 21)]),
	]);

	let error = groups.state(3).unwrap_err();
	assert!(error.to_string().contains("cycle"), "{error}");
}

#[test]
fn build_starts_from_a_cached_ancestor() {
	let mut groups = state_groups([(2, Some(1), vec![]), (3, Some(2), vec![(2, 21)])]);
	groups.cache.insert(2, state(&[(3, 30)]));

	let built = groups.build(3).expect("the ancestor is cached");
	assert_eq!(built, state(&[(3, 30), (2, 21)]));
}

#[test]
fn parent_before_takes_a_delta_of_just_the_event() {
	let groups = state_groups([(1, None, vec![(1, 10)]), (2, Some(1), vec![(2, 20)])]);

	assert_eq!(groups.parent_before(2, 2, 20), Some(1));
	assert_eq!(groups.parent_before(2, 2, 21), None);
	assert_eq!(groups.parent_before(1, 1, 10), None);
}

#[test]
fn parent_before_refuses_a_wider_delta() {
	let groups = state_groups([(1, None, vec![]), (2, Some(1), vec![(1, 10), (2, 20)])]);

	assert_eq!(groups.parent_before(2, 2, 20), None);
}

/// The group shared with neighbouring events, or the state computed for this
/// one alone; panics on neither.
fn chosen(
	groups: &mut StateGroups,
	after: i64,
	key: u64,
	event: u64,
	prevs: &[Option<i64>],
) -> Result<i64, CompressedState> {
	match groups
		.choose_before(after, key, event, prevs)
		.expect("every group is present")
	{
		| Some(Before::Group(group)) => Ok(group),
		| Some(Before::Computed(state)) => Err(state),
		| None => panic!("the groups determine the state before"),
	}
}

#[test]
fn the_parent_is_taken_when_the_predecessors_agree_with_it() {
	let mut groups = state_groups([
		(1, None, vec![(1, 10), (2, 20)]),
		(2, Some(1), vec![(2, 21)]),
		(3, Some(2), vec![(2, 22)]),
	]);

	assert_eq!(chosen(&mut groups, 3, 2, 22, &[Some(2)]), Ok(2));
}

#[test]
fn a_compressed_parent_is_overruled_by_the_predecessors() {
	// rust-synapse-compress-state moved 3 from 2 onto 1, keeping its delta.
	let mut groups = state_groups([
		(1, None, vec![(1, 10), (2, 20)]),
		(2, Some(1), vec![(2, 21)]),
		(3, Some(1), vec![(2, 22)]),
	]);

	assert_eq!(
		chosen(&mut groups, 3, 2, 22, &[Some(2)]),
		Err(compress(&state(&[(1, 10), (2, 21)])))
	);
}

#[test]
fn disagreeing_predecessors_leave_the_parent() {
	let mut groups = state_groups([
		(1, None, vec![(1, 10), (2, 20)]),
		(2, Some(1), vec![(2, 21)]),
		(3, Some(1), vec![(2, 22)]),
		(4, Some(1), vec![(2, 23)]),
	]);

	assert_eq!(chosen(&mut groups, 4, 2, 23, &[Some(2), Some(3)]), Ok(1));
	assert_eq!(chosen(&mut groups, 4, 2, 23, &[Some(2), None]), Ok(1));
}

#[test]
fn without_a_parent_the_predecessors_decide() {
	let mut groups = state_groups([
		(1, None, vec![(1, 10), (2, 20)]),
		(2, Some(1), vec![(2, 21), (3, 30)]),
		(3, Some(1), vec![(3, 31)]),
	]);

	assert_eq!(
		chosen(&mut groups, 2, 2, 21, &[Some(1), Some(3)]),
		Err(compress(&state(&[(1, 10), (2, 20), (3, 30)])))
	);
	assert!(
		groups
			.choose_before(2, 2, 21, &[Some(1), None])
			.expect("every group is present")
			.is_none()
	);
}

#[test]
fn before_the_create_event_is_empty() {
	let mut groups = state_groups([(1, None, vec![(1, 10)])]);

	assert_eq!(chosen(&mut groups, 1, 1, 10, &[]), Err(compress(&state(&[]))));
}
